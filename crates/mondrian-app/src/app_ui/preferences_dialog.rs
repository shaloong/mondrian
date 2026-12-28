//! App UI Preferences dialog.
//!
//! This dialog owns the product settings surface for the custom UI shell. It
//! deliberately depends on app-shell actions instead of legacy egui preference
//! state so each preference can be migrated into a clean, typed boundary.

use super::cache_preferences::{CachePreferencesModel, CachePreferencesPane};
use super::icons::AppIcon;
use super::workspace_catalog::WorkspaceLabel;
use mondrian_core::display_contract::DisplayOutputSnapshot;
use mondrian_core::{
    Color, DisplayCalibrationPolicy, DisplayManagementPolicy, IccRenderingIntent,
    MonitorOutputIntent, ViewerDisplayMode,
};
use mondrian_editor_state::state::WorkspacePreset;
use mondrian_export::preset::TimelineExportRange;
use mondrian_media::{RealtimeAudioOutputDeviceCatalog, RealtimeAudioOutputDeviceSelection};
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, Widget};
use mondrian_ui_theme::{ThemePreference, ThemePreset};
use mondrian_ui_widgets::{
    Button, ContextMenu, DialogSurface, Dropdown, FlexChild, FlexContainer, IconButton, Label,
    MenuItem, ScrollView, SegmentedButtonGroup, SegmentedButtonItem, TextInput, VectorIcon,
    ViewerCanvasBackground, WaveformDisplay,
};
use std::path::Path;

use crate::app::ui_actions::{
    app_shell_close_modal_action, app_shell_preferences_audio_output_device_changed_action,
    app_shell_preferences_audio_output_layout_changed_action,
    app_shell_preferences_display_management_changed_action,
    app_shell_preferences_locale_changed_action,
    app_shell_preferences_refresh_audio_output_devices_action,
    app_shell_preferences_select_display_icc_profile_action,
    app_shell_preferences_shortcut_disabled_action, app_shell_preferences_shortcut_rebound_action,
    app_shell_preferences_shortcut_reset_action, app_shell_preferences_tab_changed_action,
    app_shell_preferences_theme_changed_action,
    app_shell_preferences_viewer_background_changed_action,
    app_shell_preferences_waveform_display_changed_action, PreferencesShortcutReboundPayload,
    PreferencesTabPayload,
};
use crate::app::AppState;
use crate::app_ui::audio_device_catalog::AudioOutputDeviceCatalogState;
use crate::app_ui::background_runtime::APP_UI_BACKGROUND_WORKERS;
use crate::app_ui::commands::{command_by_id, AppUiCommandCategory};
use crate::app_ui::localization::{AppUiLocale, AppUiLocalePreference, Localizer};
use crate::app_ui::product_logging::DEFAULT_APP_UI_LOG_FILTER;
use crate::app_ui::shortcuts::{
    active_shortcuts, default_shortcuts, AppUiShortcutBinding, AppUiShortcutKey,
    AppUiShortcutOverride,
};

const CARD_MIN_WIDTH: f32 = 680.0;
const CARD_WIDTH: f32 = 780.0;
const CARD_MIN_HEIGHT: f32 = 360.0;
const CARD_HEIGHT: f32 = 496.0;
const CONTENT_PADDING: f32 = 24.0;
const BODY_FONT_SIZE: f32 = 13.0;
const NAV_WIDTH: f32 = 132.0;
const NAV_BUTTON_HEIGHT: f32 = 32.0;
const NAV_BUTTON_GAP: f32 = 4.0;
const SIDEBAR_WIDTH: f32 = 160.0;
const SIDEBAR_PADDING: f32 = 14.0;
const CONTENT_GAP: f32 = CONTENT_PADDING;
const SHORTCUT_SEARCH_HEIGHT: f32 = 32.0;
const SHORTCUT_SECTION_HEIGHT: f32 = 30.0;
const SHORTCUT_ROW_HEIGHT: f32 = 38.0;
const SHORTCUT_ACTION_MENU_WIDTH: f32 = 116.0;
const SHORTCUT_SCROLLBAR_GAP: f32 = 10.0;
const SHORTCUT_KEYCAP_HEIGHT: f32 = 24.0;
const SHORTCUT_KEYCAP_SEPARATOR: f32 = 16.0;
const SHORTCUT_KEYCAP_PADDING_X: f32 = 8.0;
const SHORTCUT_KEYCAP_MIN_WIDTH: f32 = 24.0;
const SHORTCUT_KEYCAP_ACTION_GAP: f32 = 6.0;
const SHORTCUT_CHEVRON_SIZE: f32 = 12.0;
const PREFERENCES_INTERACTIVE_CHILD_COUNT: usize = PreferencesDialogTab::ALL.len() + 15;

pub(super) const CHEVRON_RIGHT_SVG: &str = r#"<svg viewBox="0 0 16 16"><path d="M6 4l4 4-4 4" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;
pub(super) const CHEVRON_DOWN_SVG: &str = r#"<svg viewBox="0 0 16 16"><path d="M4 6l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;

/// Read-only settings/status snapshot shown by the app UI preferences UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUiPreferencesModel {
    /// Persisted machine-local language preference.
    pub locale_preference: AppUiLocalePreference,
    /// Resolved locale used to project text for this UI snapshot.
    pub locale: AppUiLocale,
    pub theme_preference: ThemePreference,
    pub resolved_theme_preset: ThemePreset,
    pub theme_label: String,
    pub project_status: String,
    pub workspace: WorkspaceLabel,
    pub sequence_summary: String,
    pub proxy_mode: String,
    pub audio_clock: String,
    pub audio_sample_rate: String,
    pub audio_output_device_selection: RealtimeAudioOutputDeviceSelection,
    pub audio_output_device_label: String,
    pub audio_output_device_catalog: AudioOutputDeviceCatalogState,
    pub audio_output_layout: mondrian_core::AudioChannelLayout,
    pub export_range: String,
    pub export_output: String,
    pub runtime_diagnostics: String,
    pub log_filter: String,
    pub background_workers: String,
    pub shortcut_rows: Vec<ShortcutPreferenceRow>,
    pub waveform_display: WaveformDisplay,
    pub waveform_display_label: String,
    pub viewer_canvas_background: ViewerCanvasBackground,
    pub viewer_canvas_background_label: String,
    pub display_management: DisplayManagementPolicy,
    pub display_engine_name: String,
    pub monitor_output_choices: Vec<MonitorOutputChoice>,
    pub display_output_snapshot: Option<DisplayOutputSnapshot>,
    pub(crate) cache_preferences: CachePreferencesModel,
}

/// One engine-qualified monitor target offered by display preferences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorOutputChoice {
    pub label: String,
    pub intent: MonitorOutputIntent,
}

/// One shortcut row shown in the app UI preferences UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutPreferenceRow {
    pub id: String,
    pub command_title: String,
    pub category: AppUiCommandCategory,
    pub binding_label: String,
    pub default_binding_label: String,
    pub overridden: bool,
    pub disabled: bool,
    pub conflict_owner: Option<String>,
    pub search_text: String,
}

impl AppUiPreferencesModel {
    /// Resolve the chosen locale against the captured desktop language.
    pub fn set_locale_preference(
        &mut self,
        preference: AppUiLocalePreference,
        system_tag: Option<&str>,
    ) {
        self.locale_preference = preference;
        self.locale = preference.resolve(system_tag);
    }

    /// Replace only the low-frequency physical-device observation.
    pub fn set_audio_output_device_catalog(&mut self, catalog: AudioOutputDeviceCatalogState) {
        self.audio_output_device_label =
            audio_output_device_label(&self.audio_output_device_selection, &catalog);
        self.audio_output_device_catalog = catalog;
    }

    /// Replace the latest structured monitor/surface/display diagnosis.
    pub fn set_display_output_snapshot(&mut self, snapshot: Option<DisplayOutputSnapshot>) {
        self.display_output_snapshot = snapshot;
    }

    /// Build the preferences model from the state actually owned by the
    /// app UI product shell.
    pub fn from_app_state(
        state: &AppState,
        workspace: WorkspacePreset,
        theme_preference: ThemePreference,
        resolved_theme_preset: ThemePreset,
    ) -> Self {
        Self::from_app_state_with_shortcut_overrides(
            state,
            workspace,
            theme_preference,
            resolved_theme_preset,
            &[],
            WaveformDisplay::BottomAligned,
            ViewerCanvasBackground::Checkerboard,
        )
    }

    /// Build the preferences model using the active app UI shortcut table.
    pub fn from_app_state_with_shortcut_overrides(
        state: &AppState,
        workspace: WorkspacePreset,
        theme_preference: ThemePreference,
        resolved_theme_preset: ThemePreset,
        shortcut_overrides: &[AppUiShortcutOverride],
        waveform_display: WaveformDisplay,
        viewer_canvas_background: ViewerCanvasBackground,
    ) -> Self {
        Self::from_app_state_with_shortcut_overrides_and_audio_output(
            state,
            workspace,
            theme_preference,
            resolved_theme_preset,
            shortcut_overrides,
            waveform_display,
            viewer_canvas_background,
            RealtimeAudioOutputDeviceSelection::SystemDefault,
            AudioOutputDeviceCatalogState::Loading,
        )
    }

    /// Build the preferences model with one runtime audio-device observation.
    #[allow(clippy::too_many_arguments)]
    pub fn from_app_state_with_shortcut_overrides_and_audio_output(
        state: &AppState,
        workspace: WorkspacePreset,
        theme_preference: ThemePreference,
        resolved_theme_preset: ThemePreset,
        shortcut_overrides: &[AppUiShortcutOverride],
        waveform_display: WaveformDisplay,
        viewer_canvas_background: ViewerCanvasBackground,
        audio_output_device_selection: RealtimeAudioOutputDeviceSelection,
        audio_output_device_catalog: AudioOutputDeviceCatalogState,
    ) -> Self {
        let project_status = state
            .current_project_path()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "未打开项目".to_owned());
        let sequence_summary = state
            .active_sequence()
            .map(|sequence| {
                format!(
                    "{} · {}x{} · {} fps",
                    sequence.name,
                    sequence.settings.resolution.width,
                    sequence.settings.resolution.height,
                    sequence.settings.frame_rate
                )
            })
            .unwrap_or_else(|| "没有活动序列".to_owned());
        let audio_output_device_label =
            audio_output_device_label(&audio_output_device_selection, &audio_output_device_catalog);
        let display_management = state.viewer_display_management().clone();
        let engine = state.project_color_environment().engine();
        Self {
            locale_preference: AppUiLocalePreference::System,
            locale: AppUiLocale::ZhCn,
            theme_preference,
            resolved_theme_preset,
            theme_label: theme_preference.display_name().to_owned(),
            project_status,
            workspace: WorkspaceLabel::Preset(workspace),
            sequence_summary,
            proxy_mode: enabled_label(state.should_auto_generate_proxy_for_import()),
            audio_clock: state
                .playback_clock_master()
                .map(|master| format!("{master:?}"))
                .unwrap_or_else(|| "Inactive".to_owned()),
            audio_sample_rate: format!("{} Hz", state.audio_sample_rate),
            audio_output_device_selection,
            audio_output_device_label,
            audio_output_device_catalog,
            audio_output_layout: super::preferences_store::default_audio_output_layout(),
            export_range: export_range_label(state.export_draft.range).to_owned(),
            export_output: if state.export_draft.output_path.trim().is_empty() {
                "未选择".to_owned()
            } else {
                state.export_draft.output_path.clone()
            },
            runtime_diagnostics: "跟踪已启用".to_owned(),
            log_filter: format!("RUST_LOG / {DEFAULT_APP_UI_LOG_FILTER}"),
            background_workers: APP_UI_BACKGROUND_WORKERS.to_string(),
            shortcut_rows: shortcut_preference_rows(shortcut_overrides),
            waveform_display,
            waveform_display_label: waveform_display_label(waveform_display).to_owned(),
            viewer_canvas_background,
            viewer_canvas_background_label: viewer_canvas_background_label(
                viewer_canvas_background,
            )
            .to_owned(),
            display_management,
            display_engine_name: engine.name().to_owned(),
            monitor_output_choices: monitor_output_choices(engine),
            display_output_snapshot: None,
            cache_preferences: CachePreferencesModel::default(),
        }
    }
}

impl Default for AppUiPreferencesModel {
    fn default() -> Self {
        Self {
            locale_preference: AppUiLocalePreference::System,
            locale: AppUiLocale::ZhCn,
            theme_preference: ThemePreference::System,
            resolved_theme_preset: ThemePreset::Dark,
            theme_label: ThemePreference::System.display_name().to_owned(),
            project_status: "未打开项目".to_owned(),
            workspace: WorkspaceLabel::Preset(WorkspacePreset::Editing),
            sequence_summary: "没有活动序列".to_owned(),
            proxy_mode: enabled_label(false),
            audio_clock: "Inactive".to_owned(),
            audio_sample_rate: "48000 Hz".to_owned(),
            audio_output_device_selection: RealtimeAudioOutputDeviceSelection::SystemDefault,
            audio_output_device_label: "系统默认".to_owned(),
            audio_output_device_catalog: AudioOutputDeviceCatalogState::Loading,
            audio_output_layout: super::preferences_store::default_audio_output_layout(),
            export_range: export_range_label(TimelineExportRange::SequenceInOut).to_owned(),
            export_output: "未选择".to_owned(),
            runtime_diagnostics: "跟踪已启用".to_owned(),
            log_filter: format!("RUST_LOG / {DEFAULT_APP_UI_LOG_FILTER}"),
            background_workers: APP_UI_BACKGROUND_WORKERS.to_string(),
            shortcut_rows: shortcut_preference_rows(&[]),
            waveform_display: WaveformDisplay::BottomAligned,
            waveform_display_label: "整流".to_owned(),
            viewer_canvas_background: ViewerCanvasBackground::Checkerboard,
            viewer_canvas_background_label: "棋盘格".to_owned(),
            display_management: DisplayManagementPolicy::default(),
            display_engine_name: "Mondrian Standard".to_owned(),
            monitor_output_choices: monitor_output_choices(
                &mondrian_core::ColorEngine::mondrian_standard(),
            ),
            display_output_snapshot: None,
            cache_preferences: CachePreferencesModel::default(),
        }
    }
}

/// Product preferences section shown by the app UI shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreferencesDialogTab {
    General,
    Media,
    Cache,
    Display,
    Shortcuts,
    /// Installed extensions, permissions and host plug-in installation.
    Extensions,
    Developer,
}

impl PreferencesDialogTab {
    const ALL: [Self; 7] = [
        Self::General,
        Self::Media,
        Self::Cache,
        Self::Display,
        Self::Shortcuts,
        Self::Extensions,
        Self::Developer,
    ];

    fn label(self, locale: AppUiLocale) -> String {
        match self {
            Self::General => pref_text(locale, "preferences-tab-general"),
            Self::Media => pref_text(locale, "preferences-tab-media"),
            Self::Cache => pref_text(locale, "preferences-tab-cache"),
            Self::Display => pref_text(locale, "preferences-tab-display"),
            Self::Shortcuts => pref_text(locale, "preferences-tab-shortcuts"),
            Self::Extensions => pref_text(locale, "preferences-category-extensions"),
            Self::Developer => pref_text(locale, "preferences-tab-developer"),
        }
    }

    fn action(self) -> mondrian_editor_state::Action {
        app_shell_preferences_tab_changed_action(match self {
            Self::Extensions => return super::extensions::manager_action(),
            Self::General => PreferencesTabPayload::General,
            Self::Media => PreferencesTabPayload::Media,
            Self::Cache => PreferencesTabPayload::Cache,
            Self::Display => PreferencesTabPayload::Display,
            Self::Shortcuts => PreferencesTabPayload::Shortcuts,
            Self::Developer => PreferencesTabPayload::Developer,
        })
    }
}

impl From<PreferencesTabPayload> for PreferencesDialogTab {
    fn from(value: PreferencesTabPayload) -> Self {
        match value {
            PreferencesTabPayload::General => Self::General,
            PreferencesTabPayload::Media => Self::Media,
            PreferencesTabPayload::Cache => Self::Cache,
            PreferencesTabPayload::Display => Self::Display,
            PreferencesTabPayload::Shortcuts => Self::Shortcuts,
            PreferencesTabPayload::Developer => Self::Developer,
        }
    }
}

/// Preferences modal for the app UI product shell.
pub struct PreferencesDialog {
    id: WidgetId,
    active_tab: PreferencesDialogTab,
    pub(super) extensions: Option<Box<super::extensions::Manager>>,
    model: AppUiPreferencesModel,
    localizer: Option<Localizer>,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    shortcut_viewport: Rect,
    shortcut_scroll_offset: f32,
    shortcut_search: TextInput,
    shortcut_search_query: String,
    shortcut_sections: Vec<ShortcutSectionState>,
    shortcut_layout_rows: Vec<ShortcutLayoutRow>,
    hovered_shortcut_id: Option<String>,
    shortcut_actions_menu: Option<ShortcutActionMenuState>,
    shortcut_capture: Option<ShortcutCaptureState>,
    collapsed_chevron: Option<VectorIcon>,
    expanded_chevron: Option<VectorIcon>,
    nav_buttons: Vec<Button>,
    theme_group: SegmentedButtonGroup,
    locale_dropdown: Dropdown,
    waveform_group: SegmentedButtonGroup,
    viewer_background_group: SegmentedButtonGroup,
    audio_output_device_dropdown: Dropdown,
    monitor_output_dropdown: Dropdown,
    calibration_dropdown: Dropdown,
    icc_rendering_intent_group: SegmentedButtonGroup,
    hdr_policy_group: SegmentedButtonGroup,
    select_icc_profile_button: Button,
    content_labels: Vec<Label>,
    cache_pane: CachePreferencesPane,
    page_title: Label,
    diagnostics: ScrollView,
    close_button: IconButton,
}

#[derive(Debug, Clone)]
struct ShortcutSectionState {
    category: AppUiCommandCategory,
    collapsed: bool,
}

#[derive(Debug, Clone)]
struct ShortcutLayoutRow {
    kind: ShortcutLayoutRowKind,
    rect: Rect,
}

#[derive(Debug, Clone)]
enum ShortcutLayoutRowKind {
    Section {
        category: AppUiCommandCategory,
        title: String,
        collapsed: bool,
    },
    Command {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShortcutCaptureState {
    id: String,
    pending: Option<AppUiShortcutBinding>,
    conflict_owner: Option<String>,
}

struct ShortcutActionMenuState {
    id: String,
    menu: ContextMenu,
}

impl PreferencesDialog {
    /// Build the preferences dialog with the default General tab.
    pub fn new() -> Self {
        Self::with_model(AppUiPreferencesModel::default())
    }

    /// Build the preferences dialog from an explicit model.
    pub fn with_model(model: AppUiPreferencesModel) -> Self {
        Self::with_model_and_tab(model, PreferencesDialogTab::General)
    }

    /// Build the preferences dialog from an explicit model and active tab.
    pub fn with_model_and_tab(
        model: AppUiPreferencesModel,
        active_tab: PreferencesDialogTab,
    ) -> Self {
        let locale = model.locale;
        let nav_buttons = PreferencesDialogTab::ALL
            .into_iter()
            .map(|tab| {
                Button::new(tab.label(locale))
                    .minimal()
                    .text_left()
                    .active(tab == active_tab)
                    .on_click(tab.action())
            })
            .collect();
        let theme_selected = ThemePreference::ALL
            .iter()
            .position(|preference| *preference == model.theme_preference)
            .unwrap_or(0);
        let theme_group = SegmentedButtonGroup::new(
            ThemePreference::ALL
                .into_iter()
                .map(|preference| {
                    SegmentedButtonItem::new(
                        pref_value(locale, preference.display_name()),
                        app_shell_preferences_theme_changed_action(preference),
                    )
                })
                .collect(),
            theme_selected,
        );
        let locale_dropdown = locale_dropdown(&model);
        let waveform_selected = match model.waveform_display {
            WaveformDisplay::BottomAligned => 0,
            WaveformDisplay::Centered => 1,
        };
        let waveform_group = SegmentedButtonGroup::new(
            vec![
                SegmentedButtonItem::new(
                    pref_text(locale, "preferences-waveform-rectified"),
                    app_shell_preferences_waveform_display_changed_action(
                        WaveformDisplay::BottomAligned,
                    ),
                ),
                SegmentedButtonItem::new(
                    pref_text(locale, "preferences-waveform-full"),
                    app_shell_preferences_waveform_display_changed_action(
                        WaveformDisplay::Centered,
                    ),
                ),
            ],
            waveform_selected,
        );
        let viewer_background_selected = match model.viewer_canvas_background {
            ViewerCanvasBackground::Checkerboard => 0,
            ViewerCanvasBackground::Black => 1,
        };
        let viewer_background_group = SegmentedButtonGroup::new(
            vec![
                SegmentedButtonItem::new(
                    pref_text(locale, "preferences-canvas-checkerboard"),
                    app_shell_preferences_viewer_background_changed_action(
                        ViewerCanvasBackground::Checkerboard,
                    ),
                ),
                SegmentedButtonItem::new(
                    pref_text(locale, "preferences-canvas-black"),
                    app_shell_preferences_viewer_background_changed_action(
                        ViewerCanvasBackground::Black,
                    ),
                ),
            ],
            viewer_background_selected,
        );
        let audio_output_device_dropdown = audio_output_device_dropdown(&model);
        let monitor_output_dropdown = monitor_output_dropdown(&model);
        let calibration_dropdown = calibration_dropdown(&model);
        let icc_rendering_intent_group = icc_rendering_intent_group(&model);
        let hdr_policy_group = hdr_policy_group(&model);
        let cache_pane = CachePreferencesPane::new(model.cache_preferences.clone(), locale);
        let mut dialog = Self {
            id: WidgetId::new(),
            active_tab,
            extensions: None,
            localizer: Localizer::new(locale).ok(),
            model,
            surface: DialogSurface::new(
                Size::new(CARD_MIN_WIDTH, CARD_MIN_HEIGHT),
                Size::new(CARD_WIDTH, CARD_HEIGHT),
            )
            .with_content_padding(CONTENT_PADDING),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            shortcut_viewport: Rect::ZERO,
            shortcut_scroll_offset: 0.0,
            shortcut_search: TextInput::new(pref_text(locale, "preferences-search"))
                .with_search_icon(AppIcon::Search.vector_icon().ok()),
            shortcut_search_query: String::new(),
            shortcut_sections: default_shortcut_sections(),
            shortcut_layout_rows: Vec::new(),
            hovered_shortcut_id: None,
            shortcut_actions_menu: None,
            shortcut_capture: None,
            collapsed_chevron: VectorIcon::from_svg_str(CHEVRON_RIGHT_SVG).ok(),
            expanded_chevron: VectorIcon::from_svg_str(CHEVRON_DOWN_SVG).ok(),
            nav_buttons,
            theme_group,
            locale_dropdown,
            waveform_group,
            viewer_background_group,
            audio_output_device_dropdown,
            monitor_output_dropdown,
            calibration_dropdown,
            icc_rendering_intent_group,
            hdr_policy_group,
            select_icc_profile_button: Button::new(pref_text(locale, "preferences-select-icc"))
                .on_click(app_shell_preferences_select_display_icc_profile_action()),
            content_labels: Vec::new(),
            cache_pane,
            page_title: Label::new(""),
            diagnostics: ScrollView::new(None),
            close_button: AppIcon::Close
                .icon_button()
                .expect("bundled close icon")
                .with_tooltip(pref_text(locale, "preferences-close"))
                .on_click(app_shell_close_modal_action()),
        };
        dialog.rebuild_content();
        dialog
    }

    /// Current selected preferences section.
    pub fn active_tab(&self) -> PreferencesDialogTab {
        self.active_tab
    }

    /// Current settings/status snapshot backing the dialog.
    pub fn model(&self) -> &AppUiPreferencesModel {
        &self.model
    }

    /// Update the snapshot while retaining the search editor, dropdown ids and shortcut capture.
    pub fn set_model(&mut self, model: AppUiPreferencesModel) {
        if self.model == model {
            return;
        }
        let locale_changed = self.model.locale != model.locale;
        self.model = model;
        self.cache_pane
            .set_model(self.model.cache_preferences.clone(), self.model.locale);
        if locale_changed {
            self.localizer = Localizer::new(self.model.locale).ok();
            let translated = Self::with_model_and_tab(self.model.clone(), self.active_tab);
            self.nav_buttons = translated.nav_buttons;
            self.theme_group = translated.theme_group;
            self.waveform_group = translated.waveform_group;
            self.viewer_background_group = translated.viewer_background_group;
            self.icc_rendering_intent_group = translated.icc_rendering_intent_group;
            self.hdr_policy_group = translated.hdr_policy_group;
            self.select_icc_profile_button = translated.select_icc_profile_button;
            self.close_button = translated.close_button;
            self.shortcut_search
                .set_placeholder(pref_text(self.model.locale, "preferences-search"));
        }
        let theme_selected = ThemePreference::ALL
            .iter()
            .position(|preference| *preference == self.model.theme_preference)
            .unwrap_or(0);
        self.theme_group.set_selected_index(theme_selected);
        self.locale_dropdown
            .set_model(locale_label(&self.model), locale_items(&self.model));
        self.waveform_group.set_selected_index(
            if self.model.waveform_display == WaveformDisplay::BottomAligned {
                0
            } else {
                1
            },
        );
        self.viewer_background_group.set_selected_index(
            if self.model.viewer_canvas_background == ViewerCanvasBackground::Checkerboard {
                0
            } else {
                1
            },
        );
        self.audio_output_device_dropdown.set_model(
            localized_audio_output_device_label(
                self.model.locale,
                &self.model.audio_output_device_selection,
                &self.model.audio_output_device_catalog,
            ),
            audio_output_device_items(&self.model),
        );
        self.monitor_output_dropdown.set_model(
            monitor_output_label(&self.model),
            monitor_output_items(&self.model),
        );
        self.calibration_dropdown.set_model(
            calibration_label(
                self.model.locale,
                self.model.display_management.calibration(),
            ),
            calibration_items(&self.model),
        );
        self.icc_rendering_intent_group.set_selected_index(icc_rendering_intent_index(
            self.model.display_management.icc_rendering_intent(),
        ));
        self.hdr_policy_group.set_selected_index(hdr_policy_index(
            self.model.display_management.viewer_mode(),
        ));
        if self
            .shortcut_capture
            .as_ref()
            .map(|capture| capture.id.as_str())
            .is_some_and(|id| !self.model.shortcut_rows.iter().any(|row| row.id == id))
        {
            self.shortcut_capture = None;
        }
        self.shortcut_actions_menu = self
            .shortcut_actions_menu
            .take()
            .filter(|state| self.model.shortcut_rows.iter().any(|row| row.id == state.id));
        self.clamp_shortcut_scroll();
        self.rebuild_content();
        if self.bounds.width > 0.0 && self.bounds.height > 0.0 {
            self.layout(self.bounds);
        }
        if locale_changed
            && let Some(id) = self.shortcut_actions_menu.as_ref().map(|state| state.id.clone())
            && let Some(anchor) = self.action_menu_anchor_for(&id)
        {
            self.shortcut_actions_menu = self.shortcut_action_menu_for(&id, anchor);
        }
    }

    pub(crate) fn set_cache_model(&mut self, model: CachePreferencesModel) {
        let policy_changed = self.model.cache_preferences.saved != model.saved;
        self.model.cache_preferences = model.clone();
        self.cache_pane.set_model(model, self.model.locale);
        if policy_changed
            && self.active_tab == PreferencesDialogTab::Cache
            && self.bounds.width > 0.0
            && self.bounds.height > 0.0
        {
            self.layout(self.bounds);
        }
    }

    pub(super) fn show_extensions(&mut self, manager: Box<super::extensions::Manager>) {
        self.extensions = Some(manager);
        self.set_active_tab(PreferencesDialogTab::Extensions);
    }

    /// Select one preferences section and rebuild its view model.
    pub fn set_active_tab(&mut self, tab: PreferencesDialogTab) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        if tab != PreferencesDialogTab::Extensions {
            // Leaving the page also retires pending package reviews and their tokens.
            self.extensions = None;
        }
        for (i, button) in self.nav_buttons.iter_mut().enumerate() {
            button.set_active(PreferencesDialogTab::ALL[i] == tab);
        }
        if self.active_tab != PreferencesDialogTab::Shortcuts {
            self.shortcut_capture = None;
            self.shortcut_actions_menu = None;
            self.hovered_shortcut_id = None;
        }
        self.clamp_shortcut_scroll();
        self.rebuild_content();
        if self.bounds.width > 0.0 && self.bounds.height > 0.0 {
            self.layout(self.bounds);
        }
    }

    fn rebuild_content(&mut self) {
        let locale = self.model.locale;
        let title = match self.active_tab {
            PreferencesDialogTab::General => pref_text(locale, "preferences-appearance"),
            PreferencesDialogTab::Media => pref_text(locale, "preferences-audio"),
            PreferencesDialogTab::Display => pref_text(locale, "preferences-monitor-output"),
            tab => tab.label(locale),
        };
        let theme = mondrian_ui_theme::current_theme();
        self.page_title = Label::new(title)
            .popover_foreground()
            .with_font_size(theme.typography.heading_h3.font_size)
            .with_padding(0.0, 0.0);
        let label = |row: ContentRow| {
            let text = Label::new(row.text).with_font_size(BODY_FONT_SIZE).with_padding(0.0, 0.0);
            if row.heading {
                text.popover_foreground()
            } else {
                text.muted()
            }
        };
        let rows = content_rows_for_tab(self.active_tab, &self.model);
        if self.active_tab == PreferencesDialogTab::Developer {
            self.content_labels.clear();
            let controls = rows
                .into_iter()
                .map(|row| {
                    FlexChild::fixed(Box::new(
                        label(row).wrapped().with_padding(0.0, theme.spacing.xs),
                    ))
                })
                .collect();
            self.diagnostics = ScrollView::new(Some(Box::new(
                FlexContainer::column(controls).with_gap(theme.spacing.xs),
            )));
        } else {
            self.content_labels = rows.into_iter().map(label).collect();
        }
        self.rebuild_shortcut_layout_rows();
    }

    fn shortcut_content_height(&self) -> f32 {
        self.shortcut_layout_rows
            .iter()
            .map(|row| match row.kind {
                ShortcutLayoutRowKind::Section { .. } => SHORTCUT_SECTION_HEIGHT,
                ShortcutLayoutRowKind::Command { .. } => SHORTCUT_ROW_HEIGHT,
            })
            .sum()
    }

    fn max_shortcut_scroll(&self) -> f32 {
        (self.shortcut_content_height() - self.shortcut_viewport.height).max(0.0)
    }

    fn clamp_shortcut_scroll(&mut self) {
        self.shortcut_scroll_offset =
            self.shortcut_scroll_offset.clamp(0.0, self.max_shortcut_scroll());
    }

    fn rebuild_shortcut_layout_rows(&mut self) {
        self.shortcut_layout_rows.clear();
        if self.active_tab != PreferencesDialogTab::Shortcuts {
            return;
        }
        let query = normalized_search_query(&self.shortcut_search_query);
        for section in &self.shortcut_sections {
            let rows: Vec<&ShortcutPreferenceRow> = self
                .model
                .shortcut_rows
                .iter()
                .filter(|row| row.category == section.category)
                .filter(|row| {
                    query.is_empty()
                        || row.search_text.contains(&query)
                        || localized_shortcut_title(self.localizer.as_ref(), row)
                            .to_lowercase()
                            .contains(&query)
                })
                .collect();
            if rows.is_empty() {
                continue;
            }
            let collapsed = section.collapsed && query.is_empty();
            self.shortcut_layout_rows.push(ShortcutLayoutRow {
                kind: ShortcutLayoutRowKind::Section {
                    category: section.category,
                    title: pref_text(
                        self.model.locale,
                        &format!(
                            "preferences-category-{}",
                            shortcut_category_label(section.category).to_lowercase()
                        ),
                    ),
                    collapsed,
                },
                rect: Rect::ZERO,
            });
            if !collapsed {
                self.shortcut_layout_rows.extend(rows.into_iter().map(|row| ShortcutLayoutRow {
                    kind: ShortcutLayoutRowKind::Command { id: row.id.clone() },
                    rect: Rect::ZERO,
                }));
            }
        }
        if let Some(id) = self.hovered_shortcut_id.clone()
            && !self
                .shortcut_layout_rows
                .iter()
                .any(|row| matches!(&row.kind, ShortcutLayoutRowKind::Command { id: row_id } if row_id == &id))
            {
                self.hovered_shortcut_id = None;
            }
    }

    fn find_shortcut_row(&self, id: &str) -> Option<&ShortcutPreferenceRow> {
        self.model.shortcut_rows.iter().find(|row| row.id == id)
    }

    fn toggle_shortcut_section(&mut self, category: AppUiCommandCategory, ctx: &mut EventContext) {
        if let Some(section) =
            self.shortcut_sections.iter_mut().find(|section| section.category == category)
        {
            section.collapsed = !section.collapsed;
            self.rebuild_shortcut_layout_rows();
            self.layout(self.bounds);
            ctx.request_repaint();
        }
    }

    fn row_keycap_rect(&self, rect: Rect, label: &str, disabled: bool) -> Rect {
        let right = rect.x + rect.width - SHORTCUT_KEYCAP_ACTION_GAP;
        let min_left = rect.x + (rect.width * 0.4).min(180.0);
        let width = if disabled {
            keycap_part_width(&localized_text(
                self.localizer.as_ref(),
                "preferences-unbound",
            ))
        } else {
            keycap_group_width(label, false)
        }
        .min((right - min_left).max(0.0));
        Rect::new(
            right - width,
            rect.y + (rect.height - SHORTCUT_KEYCAP_HEIGHT) * 0.5,
            width,
            SHORTCUT_KEYCAP_HEIGHT,
        )
    }

    fn row_action_rect(keycap: Rect) -> Rect {
        let size = 30.0;
        Rect::new(
            keycap.x - SHORTCUT_KEYCAP_ACTION_GAP - size,
            keycap.center().y - size * 0.5,
            size,
            size,
        )
    }

    fn action_menu_anchor_for(&self, id: &str) -> Option<Point> {
        let row = self.shortcut_layout_rows.iter().find(|row| {
            matches!(&row.kind, ShortcutLayoutRowKind::Command { id: row_id } if row_id == id)
        })?;
        let command = self.find_shortcut_row(id)?;
        let action = Self::row_action_rect(self.row_keycap_rect(
            row.rect,
            &command.binding_label,
            command.disabled,
        ));
        Some(Point::new(
            (action.x + action.width - SHORTCUT_ACTION_MENU_WIDTH).max(self.shortcut_viewport.x),
            action.y + action.height,
        ))
    }

    fn shortcut_action_menu_for(&self, id: &str, anchor: Point) -> Option<ShortcutActionMenuState> {
        let locale = self.model.locale;
        let row = self.find_shortcut_row(id)?;
        let reset = MenuItem::new(
            pref_text(locale, "preferences-reset"),
            app_shell_preferences_shortcut_reset_action(row.id.clone()),
        );
        let reset = if row.overridden {
            reset
        } else {
            reset.disabled()
        };
        let disable = MenuItem::new(
            pref_text(locale, "preferences-disable"),
            app_shell_preferences_shortcut_disabled_action(row.id.clone()),
        );
        let disable = if row.disabled {
            disable.disabled()
        } else {
            disable
        };
        Some(ShortcutActionMenuState {
            id: row.id.clone(),
            menu: ContextMenu::new(anchor, vec![reset, disable])
                .with_accessible_name(pref_text(locale, "preferences-tab-shortcuts")),
        })
    }

    fn shortcut_row_at(&self, position: Point) -> Option<&ShortcutLayoutRow> {
        if !self.shortcut_viewport.contains(position) {
            return None;
        }
        self.shortcut_layout_rows.iter().find(|row| row.rect.contains(position))
    }

    fn shortcut_conflict_owner(&self, id: &str, binding: AppUiShortcutBinding) -> Option<String> {
        let label = binding.label();
        self.model
            .shortcut_rows
            .iter()
            .find(|row| row.id != id && !row.disabled && row.binding_label == label)
            .map(|row| row.id.clone())
    }

    fn begin_shortcut_capture(&mut self, id: String, ctx: &mut EventContext) {
        self.shortcut_capture =
            Some(ShortcutCaptureState { id, pending: None, conflict_owner: None });
        self.shortcut_actions_menu = None;
        ctx.request_repaint();
    }

    fn cancel_shortcut_capture(&mut self, ctx: &mut EventContext) {
        if self.shortcut_capture.take().is_some() {
            ctx.request_repaint();
        }
    }

    fn commit_shortcut_capture(&mut self, ctx: &mut EventContext) -> EventResult {
        let Some(capture) = self.shortcut_capture.clone() else {
            return EventResult::Ignored;
        };
        let Some(binding) = capture.pending else {
            return EventResult::Handled;
        };
        (ctx.dispatch)(app_shell_preferences_shortcut_rebound_action(
            PreferencesShortcutReboundPayload {
                id: capture.id,
                key: binding.key.preference_name().to_owned(),
                ctrl: binding.ctrl,
                alt: binding.alt,
                shift: binding.shift,
                meta: binding.meta,
            },
        ));
        self.shortcut_capture = None;
        ctx.request_repaint();
        EventResult::Handled
    }

    fn layout_shortcut_rows(&mut self) {
        let mut y = self.shortcut_viewport.y - self.shortcut_scroll_offset;
        for row in &mut self.shortcut_layout_rows {
            let height = match row.kind {
                ShortcutLayoutRowKind::Section { .. } => SHORTCUT_SECTION_HEIGHT,
                ShortcutLayoutRowKind::Command { .. } => SHORTCUT_ROW_HEIGHT,
            };
            row.rect = Rect::new(
                self.shortcut_viewport.x,
                y,
                (self.shortcut_viewport.width - SHORTCUT_SCROLLBAR_GAP).max(0.0),
                height,
            );
            y += height;
        }
    }

    fn set_shortcut_scroll(&mut self, offset: f32, ctx: &mut EventContext) -> EventResult {
        let old = self.shortcut_scroll_offset;
        self.shortcut_scroll_offset = offset.clamp(0.0, self.max_shortcut_scroll());
        if (self.shortcut_scroll_offset - old).abs() > 0.01 {
            self.hovered_shortcut_id = None;
            self.layout_shortcut_rows();
            ctx.request_repaint();
            EventResult::Handled
        } else {
            EventResult::Ignored
        }
    }

    fn capture_shortcut_key(
        &mut self,
        key: KeyCode,
        modifiers: Modifiers,
        ctx: &mut EventContext,
    ) -> EventResult {
        let Some(id) = self.shortcut_capture.as_ref().map(|capture| capture.id.clone()) else {
            return EventResult::Ignored;
        };
        if key == KeyCode::Escape {
            self.cancel_shortcut_capture(ctx);
            return EventResult::Handled;
        }
        if key == KeyCode::Enter {
            return self.commit_shortcut_capture(ctx);
        }
        let Some(key) = AppUiShortcutKey::from_key_code(key) else {
            return EventResult::Handled;
        };
        let binding = AppUiShortcutBinding {
            key,
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            shift: modifiers.shift,
            meta: modifiers.meta,
        };
        let conflict_owner = self.shortcut_conflict_owner(&id, binding);
        self.shortcut_capture =
            Some(ShortcutCaptureState { id, pending: Some(binding), conflict_owner });
        ctx.request_repaint();
        EventResult::Handled
    }
}

impl Default for PreferencesDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for PreferencesDialog {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, _constraint: LayoutConstraint) -> Size {
        self.surface.preferred_size()
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.card = self.surface.card_rect(bounds);
        let content = self.surface.content_rect(self.card);

        let theme = mondrian_ui_theme::current_theme();
        let spacing = &theme.spacing;
        let nav_x = self.card.x + SIDEBAR_PADDING;
        let content_x = self.card.x + SIDEBAR_WIDTH + CONTENT_GAP;
        let content_width = (content.x + content.width - content_x).max(0.0);
        let body_top = content.y + spacing.xl;
        let list_bottom = content.y + content.height;
        let close_size = spacing.viewer_transport_button_size;
        self.close_button.layout(Rect::new(
            content_x + content_width - close_size,
            content.y + (NAV_BUTTON_HEIGHT - close_size) * 0.5,
            close_size,
            close_size,
        ));
        let h = self.page_title.measure(LayoutConstraint::LOOSE).height;
        self.page_title.layout(Rect::new(
            content_x,
            content.y + (NAV_BUTTON_HEIGHT - h) * 0.5,
            (content_width - close_size - spacing.md).max(0.0),
            h,
        ));
        self.shortcut_viewport = if self.active_tab == PreferencesDialogTab::Shortcuts {
            Rect::new(
                content_x,
                body_top + SHORTCUT_SEARCH_HEIGHT + 14.0,
                (content.x + content.width - content_x).max(0.0),
                (list_bottom - (body_top + SHORTCUT_SEARCH_HEIGHT + 14.0)).max(0.0),
            )
        } else {
            Rect::ZERO
        };
        self.clamp_shortcut_scroll();
        for (index, button) in self.nav_buttons.iter_mut().enumerate() {
            button.layout(Rect::new(
                nav_x,
                content.y
                    + index as f32 * (NAV_BUTTON_HEIGHT + NAV_BUTTON_GAP)
                    + if index >= 5 { spacing.md } else { 0.0 },
                NAV_WIDTH,
                NAV_BUTTON_HEIGHT,
            ));
        }
        let label_width = (content_width * 0.34).clamp(90.0, 148.0).min(content_width);
        let control_width = (content_width - label_width).max(0.0);
        let row_height = (spacing.inspector_transform_row_height + spacing.xs)
            .min(((list_bottom - body_top) / 6.0).max(spacing.inspector_field_height));
        let field_height = spacing.inspector_field_height;
        let field = |tab, index: usize, width: f32| {
            if self.active_tab != tab {
                return Rect::ZERO;
            }
            Rect::new(
                content_x + label_width,
                body_top + index as f32 * row_height + (row_height - field_height) * 0.5,
                width.min(control_width),
                field_height,
            )
        };
        use PreferencesDialogTab::{Display, General, Media};
        self.theme_group.layout(field(General, 0, control_width));
        self.locale_dropdown.layout(field(General, 1, control_width));
        self.waveform_group.layout(field(General, 2, control_width));
        self.viewer_background_group.layout(field(General, 3, control_width));
        self.audio_output_device_dropdown.layout(field(Media, 0, control_width));
        self.monitor_output_dropdown.layout(field(Display, 0, control_width));
        self.hdr_policy_group.layout(field(Display, 1, control_width));
        let browse_width = self
            .select_icc_profile_button
            .measure(LayoutConstraint::LOOSE)
            .width
            .min(control_width * 0.45);
        self.calibration_dropdown.layout(field(
            Display,
            3,
            (control_width - browse_width - spacing.md).max(0.0),
        ));
        let mut browse = field(Display, 3, browse_width);
        if browse.width > 0.0 {
            browse.x = content_x + content_width - browse_width;
        }
        self.select_icc_profile_button.layout(browse);
        self.icc_rendering_intent_group.layout(field(Display, 4, control_width));
        if self.active_tab == PreferencesDialogTab::Shortcuts {
            self.shortcut_search.layout(Rect::new(
                content_x,
                body_top,
                (content.x + content.width - content_x).max(0.0),
                SHORTCUT_SEARCH_HEIGHT,
            ));
            self.layout_shortcut_rows();
        } else {
            self.shortcut_search.layout(Rect::ZERO);
            for row in &mut self.shortcut_layout_rows {
                row.rect = Rect::ZERO;
            }
        }
        let page_rect = Rect::new(
            content_x,
            body_top,
            content_width,
            (list_bottom - body_top).max(0.0),
        );
        if self.active_tab == PreferencesDialogTab::Developer {
            self.diagnostics.layout(page_rect);
        }
        if let Some(manager) = &mut self.extensions {
            manager.view.layout(page_rect);
        }
        self.cache_pane.panel.layout(if self.active_tab == PreferencesDialogTab::Cache {
            page_rect
        } else {
            Rect::ZERO
        });
        for (index, label) in self.content_labels.iter_mut().enumerate() {
            let y = body_top + index as f32 * row_height;
            let beside_control = match self.active_tab {
                PreferencesDialogTab::General => (0..=3).contains(&index),
                PreferencesDialogTab::Media => index == 0,
                PreferencesDialogTab::Display => matches!(index, 0 | 1 | 3 | 4),
                _ => false,
            };
            let height = label.measure(LayoutConstraint::LOOSE).height.min(row_height);
            label.layout(Rect::new(
                content_x,
                y + (row_height - height) * 0.5,
                if beside_control {
                    (label_width - spacing.md).max(0.0)
                } else {
                    content_width.max(0.0)
                },
                height,
            ));
        }
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let UiEvent::KeyDown { key, modifiers } = event
            && self.shortcut_capture.is_some()
        {
            return self.capture_shortcut_key(*key, *modifiers, ctx);
        }
        if let Some(manager) = &mut self.extensions
            && manager.view.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        match event {
            UiEvent::KeyDown { key: KeyCode::Escape | KeyCode::Enter, .. }
                if !self.accepts_text_input() =>
            {
                (ctx.dispatch)(app_shell_close_modal_action());
                return EventResult::Handled;
            }
            UiEvent::MouseDown { position, .. }
                if self.surface.is_outside_card(self.card, *position) =>
            {
                return EventResult::Handled;
            }
            _ => {}
        }

        if self.active_tab == PreferencesDialogTab::Developer
            && self.diagnostics.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        if let UiEvent::MouseWheel { delta, position, .. } = event
            && self.active_tab == PreferencesDialogTab::Shortcuts
            && self.shortcut_actions_menu.is_none()
            && self.shortcut_viewport.contains(*position)
        {
            return self.set_shortcut_scroll(self.shortcut_scroll_offset + *delta, ctx);
        }

        if self.close_button.event(event, ctx) == EventResult::Handled {
            return EventResult::Handled;
        }
        for button in &mut self.nav_buttons {
            if let UiEvent::MouseDown { position, button: MouseButton::Left, .. } = event
                && button.hit_test(*position)
                && button.can_focus()
            {
                ctx.focus.request_focus(button.id());
            }
            if button.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        if self.active_tab == PreferencesDialogTab::General {
            if self.theme_group.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
            if self.locale_dropdown.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
            if self.waveform_group.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
            if self.viewer_background_group.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        if self.active_tab == PreferencesDialogTab::Media
            && self.audio_output_device_dropdown.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        if self.active_tab == PreferencesDialogTab::Cache
            && self.cache_pane.panel.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        if self.active_tab == PreferencesDialogTab::Display {
            for widget in [
                &mut self.monitor_output_dropdown as &mut dyn Widget,
                &mut self.calibration_dropdown as &mut dyn Widget,
                &mut self.icc_rendering_intent_group as &mut dyn Widget,
                &mut self.hdr_policy_group as &mut dyn Widget,
                &mut self.select_icc_profile_button as &mut dyn Widget,
            ] {
                if widget.event(event, ctx) == EventResult::Handled {
                    return EventResult::Handled;
                }
            }
        }
        if self.active_tab == PreferencesDialogTab::Shortcuts {
            if let Some(menu_state) = &mut self.shortcut_actions_menu {
                let result = menu_state.menu.event(event, ctx);
                if !menu_state.menu.is_visible() {
                    self.shortcut_actions_menu = None;
                }
                if result == EventResult::Handled {
                    return EventResult::Handled;
                }
            }

            let before_query = self.shortcut_search.text().to_owned();
            if self.shortcut_search.event(event, ctx) == EventResult::Handled {
                let next_query = self.shortcut_search.text().to_owned();
                if next_query != before_query {
                    self.shortcut_search_query = next_query;
                    self.shortcut_scroll_offset = 0.0;
                    self.rebuild_shortcut_layout_rows();
                    self.layout(self.bounds);
                }
                return EventResult::Handled;
            }

            match event {
                UiEvent::MouseMove { position, .. } => {
                    let next_hover = if self.shortcut_viewport.contains(*position) {
                        self.shortcut_row_at(*position).and_then(|row| match &row.kind {
                            ShortcutLayoutRowKind::Command { id } => Some(id.clone()),
                            ShortcutLayoutRowKind::Section { .. } => None,
                        })
                    } else {
                        None
                    };
                    if next_hover != self.hovered_shortcut_id {
                        self.hovered_shortcut_id = next_hover;
                        ctx.request_repaint();
                    }
                }
                UiEvent::MouseDown { position, button: MouseButton::Right, .. } => {
                    if let Some(ShortcutLayoutRow {
                        kind: ShortcutLayoutRowKind::Command { id },
                        ..
                    }) = self.shortcut_row_at(*position)
                    {
                        let menu = self.shortcut_action_menu_for(id, *position);
                        self.shortcut_capture = None;
                        self.shortcut_actions_menu = menu;
                        ctx.request_repaint();
                        return EventResult::Handled;
                    }
                }
                UiEvent::MouseDown { position, button: MouseButton::Left, .. } => {
                    if self
                        .shortcut_capture
                        .as_ref()
                        .is_some_and(|capture| capture.pending.is_some())
                    {
                        let confirm = shortcut_capture_confirm_rect(self.shortcut_viewport);
                        let replace = Rect::new(
                            confirm.x + confirm.width - 148.0,
                            confirm.y + 8.0,
                            66.0,
                            24.0,
                        );
                        let cancel = Rect::new(
                            confirm.x + confirm.width - 74.0,
                            confirm.y + 8.0,
                            58.0,
                            24.0,
                        );
                        if replace.contains(*position) {
                            return self.commit_shortcut_capture(ctx);
                        }
                        if cancel.contains(*position) {
                            self.cancel_shortcut_capture(ctx);
                            return EventResult::Handled;
                        }
                        if confirm.contains(*position) {
                            return EventResult::Handled;
                        }
                    }
                    let Some(row) = self.shortcut_row_at(*position) else {
                        self.shortcut_actions_menu = None;
                        return EventResult::Ignored;
                    };
                    match &row.kind {
                        ShortcutLayoutRowKind::Section { category, .. } => {
                            self.toggle_shortcut_section(*category, ctx);
                            return EventResult::Handled;
                        }
                        ShortcutLayoutRowKind::Command { id } => {
                            let Some(shortcut) = self.find_shortcut_row(id) else {
                                return EventResult::Ignored;
                            };
                            let keycap = self.row_keycap_rect(
                                row.rect,
                                &shortcut.binding_label,
                                shortcut.disabled,
                            );
                            let action = Self::row_action_rect(keycap);
                            let capturing = self
                                .shortcut_capture
                                .as_ref()
                                .is_some_and(|capture| capture.id == *id);
                            if capturing {
                                self.cancel_shortcut_capture(ctx);
                            } else if action.contains(*position)
                                && self.hovered_shortcut_id.as_deref() == Some(id)
                                && let Some(anchor) = self.action_menu_anchor_for(id)
                            {
                                let menu = self.shortcut_action_menu_for(id, anchor);
                                self.shortcut_capture = None;
                                self.shortcut_actions_menu = menu;
                                ctx.request_repaint();
                            } else {
                                self.begin_shortcut_capture(id.clone(), ctx);
                            }
                            return EventResult::Handled;
                        }
                    }
                }
                _ => {}
            }
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        // Step 1: full card — scrim + shadow + rounded-corner popover fill
        self.surface.paint(self.bounds, self.card, ctx);

        let tokens = &ctx.theme.colors;

        // Step 2: sidebar overlay — left corners rounded to match the card,
        // right corners square where they meet the content area.
        let sidebar = Rect::new(self.card.x, self.card.y, SIDEBAR_WIDTH, self.card.height);
        let sidebar_bg = tokens.background;
        let radius = ctx.theme.spacing.radius_lg;
        ctx.encoder.draw_rect_radii(
            sidebar,
            sidebar_bg,
            CornerRadii {
                top_left: radius,
                top_right: 0.0,
                bottom_right: 0.0,
                bottom_left: radius,
            },
        );

        self.page_title.paint(ctx);
        if self.active_tab == PreferencesDialogTab::Developer {
            self.diagnostics.paint(ctx);
        }

        for button in &self.nav_buttons {
            button.paint(ctx);
        }
        if self.active_tab == PreferencesDialogTab::General {
            self.theme_group.paint(ctx);
            self.locale_dropdown.paint(ctx);
            self.waveform_group.paint(ctx);
            self.viewer_background_group.paint(ctx);
        }
        if self.active_tab == PreferencesDialogTab::Media {
            self.audio_output_device_dropdown.paint(ctx);
        }
        if self.active_tab == PreferencesDialogTab::Cache {
            self.cache_pane.panel.paint(ctx);
        }
        if let Some(manager) = &self.extensions {
            manager.view.paint(ctx);
        }
        if self.active_tab == PreferencesDialogTab::Display {
            self.monitor_output_dropdown.paint(ctx);
            self.calibration_dropdown.paint(ctx);
            self.icc_rendering_intent_group.paint(ctx);
            self.hdr_policy_group.paint(ctx);
            self.select_icc_profile_button.paint(ctx);
        }
        if self.active_tab == PreferencesDialogTab::Shortcuts {
            let localizer = self.localizer.as_ref();
            self.shortcut_search.paint(ctx);
            ctx.push_clip(self.shortcut_viewport);
            for row in &self.shortcut_layout_rows {
                if row.rect.y + row.rect.height < self.shortcut_viewport.y
                    || row.rect.y > self.shortcut_viewport.y + self.shortcut_viewport.height
                {
                    continue;
                }
                match &row.kind {
                    ShortcutLayoutRowKind::Section { title, collapsed, .. } => {
                        let icon = if *collapsed {
                            self.collapsed_chevron.as_ref()
                        } else {
                            self.expanded_chevron.as_ref()
                        };
                        paint_shortcut_section(ctx, row.rect, title, icon);
                    }
                    ShortcutLayoutRowKind::Command { id } => {
                        if let Some(command) = self.find_shortcut_row(id) {
                            let hovered = self.hovered_shortcut_id.as_deref() == Some(id);
                            let capture = self
                                .shortcut_capture
                                .as_ref()
                                .filter(|capture| capture.id == *id)
                                .map(|capture| {
                                    capture.pending.map(AppUiShortcutBinding::label).unwrap_or_else(
                                        || localized_text(localizer, "preferences-capture"),
                                    )
                                });
                            let keycap = self.row_keycap_rect(
                                row.rect,
                                capture.as_deref().unwrap_or(&command.binding_label),
                                command.disabled && capture.is_none(),
                            );
                            paint_shortcut_command_row(
                                ctx,
                                row.rect,
                                command,
                                keycap,
                                hovered,
                                capture.as_deref(),
                                localizer,
                            );
                        }
                    }
                }
            }
            ctx.pop_clip();
            if let Some(capture) = &self.shortcut_capture {
                paint_shortcut_capture_prompt(
                    ctx,
                    self.shortcut_viewport,
                    capture,
                    &self.model,
                    localizer,
                );
            }
            if let Some(menu_state) = &self.shortcut_actions_menu {
                menu_state.menu.paint_overlay(ctx);
            }
            paint_shortcut_scrollbar(
                ctx,
                self.shortcut_viewport,
                self.shortcut_scroll_offset,
                self.max_shortcut_scroll(),
            );
        } else {
            for label in &self.content_labels {
                label.paint(ctx);
            }
        }
        self.close_button.paint(ctx);
    }

    fn touch_drag(&self, position: Point) -> mondrian_ui_core::widget::TouchDrag {
        use mondrian_ui_core::widget::TouchDrag;
        if self.active_tab == PreferencesDialogTab::Shortcuts
            && self.shortcut_viewport.contains(position)
        {
            TouchDrag::Scroll
        } else {
            TouchDrag::Inherit
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn can_focus(&self) -> bool {
        true
    }

    fn accepts_text_input(&self) -> bool {
        (self.active_tab == PreferencesDialogTab::Shortcuts && self.shortcut_search.is_focused())
            || (self.active_tab == PreferencesDialogTab::Cache
                && self.cache_pane.accepts_text_input())
            || self.extensions.as_ref().is_some_and(|manager| manager.search_focused())
    }

    fn visit_accessibility_nodes(
        &self,
        visitor: &mut dyn FnMut(mondrian_ui_core::widget::AccessibilityNode),
    ) {
        if let Some(node) = self.accessibility() {
            visitor(node);
        }
        if self.active_tab == PreferencesDialogTab::Shortcuts
            && let Some(menu) = &self.shortcut_actions_menu
        {
            menu.menu.visit_accessibility_nodes(visitor);
        }
    }

    fn child_count(&self) -> usize {
        PREFERENCES_INTERACTIVE_CHILD_COUNT
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        let nav_start = 0;
        let nav_end = nav_start + self.nav_buttons.len();
        if (nav_start..nav_end).contains(&index) {
            return self.nav_buttons.get(index - nav_start).map(|button| button as &dyn Widget);
        }
        let theme_index = nav_end;
        if index == theme_index {
            return (self.active_tab == PreferencesDialogTab::General)
                .then_some(&self.theme_group as &dyn Widget);
        }
        let waveform_index = theme_index + 1;
        if index == waveform_index {
            return (self.active_tab == PreferencesDialogTab::General)
                .then_some(&self.locale_dropdown as &dyn Widget);
        }
        let waveform_index = waveform_index + 1;
        if index == waveform_index {
            return (self.active_tab == PreferencesDialogTab::General)
                .then_some(&self.waveform_group as &dyn Widget);
        }
        let viewer_background_index = waveform_index + 1;
        if index == viewer_background_index {
            return (self.active_tab == PreferencesDialogTab::General)
                .then_some(&self.viewer_background_group as &dyn Widget);
        }
        let audio_output_device_index = viewer_background_index + 1;
        if index == audio_output_device_index {
            return (self.active_tab == PreferencesDialogTab::Media)
                .then_some(&self.audio_output_device_dropdown as &dyn Widget);
        }
        let monitor_output_index = audio_output_device_index + 1;
        if index == monitor_output_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&self.monitor_output_dropdown as &dyn Widget);
        }
        let calibration_index = monitor_output_index + 1;
        if index == calibration_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&self.calibration_dropdown as &dyn Widget);
        }
        let icc_intent_index = calibration_index + 1;
        if index == icc_intent_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&self.icc_rendering_intent_group as &dyn Widget);
        }
        let hdr_policy_index = icc_intent_index + 1;
        if index == hdr_policy_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&self.hdr_policy_group as &dyn Widget);
        }
        let select_icc_index = hdr_policy_index + 1;
        if index == select_icc_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&self.select_icc_profile_button as &dyn Widget);
        }
        let search_index = select_icc_index + 1;
        if index == search_index {
            return (self.active_tab == PreferencesDialogTab::Shortcuts)
                .then_some(&self.shortcut_search as &dyn Widget);
        }
        let cache_index = search_index + 1;
        if index == cache_index {
            return (self.active_tab == PreferencesDialogTab::Cache)
                .then_some(&self.cache_pane.panel as &dyn Widget);
        }
        if index == cache_index + 2 {
            return self.extensions.as_ref().map(|manager| &manager.view as &dyn Widget);
        }
        if index == cache_index + 3 {
            return (self.active_tab == PreferencesDialogTab::Developer)
                .then_some(&self.diagnostics as &dyn Widget);
        }
        (index == cache_index + 1).then_some(&self.close_button as &dyn Widget)
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        let nav_start = 0;
        let nav_end = nav_start + self.nav_buttons.len();
        if (nav_start..nav_end).contains(&index) {
            return self
                .nav_buttons
                .get_mut(index - nav_start)
                .map(|button| button as &mut dyn Widget);
        }
        let theme_index = nav_end;
        if index == theme_index {
            return (self.active_tab == PreferencesDialogTab::General)
                .then_some(&mut self.theme_group as &mut dyn Widget);
        }
        let waveform_index = theme_index + 1;
        if index == waveform_index {
            return (self.active_tab == PreferencesDialogTab::General)
                .then_some(&mut self.locale_dropdown as &mut dyn Widget);
        }
        let waveform_index = waveform_index + 1;
        if index == waveform_index {
            return (self.active_tab == PreferencesDialogTab::General)
                .then_some(&mut self.waveform_group as &mut dyn Widget);
        }
        let viewer_background_index = waveform_index + 1;
        if index == viewer_background_index {
            return (self.active_tab == PreferencesDialogTab::General)
                .then_some(&mut self.viewer_background_group as &mut dyn Widget);
        }
        let audio_output_device_index = viewer_background_index + 1;
        if index == audio_output_device_index {
            return (self.active_tab == PreferencesDialogTab::Media)
                .then_some(&mut self.audio_output_device_dropdown as &mut dyn Widget);
        }
        let monitor_output_index = audio_output_device_index + 1;
        if index == monitor_output_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&mut self.monitor_output_dropdown as &mut dyn Widget);
        }
        let calibration_index = monitor_output_index + 1;
        if index == calibration_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&mut self.calibration_dropdown as &mut dyn Widget);
        }
        let icc_intent_index = calibration_index + 1;
        if index == icc_intent_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&mut self.icc_rendering_intent_group as &mut dyn Widget);
        }
        let hdr_policy_index = icc_intent_index + 1;
        if index == hdr_policy_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&mut self.hdr_policy_group as &mut dyn Widget);
        }
        let select_icc_index = hdr_policy_index + 1;
        if index == select_icc_index {
            return (self.active_tab == PreferencesDialogTab::Display)
                .then_some(&mut self.select_icc_profile_button as &mut dyn Widget);
        }
        let search_index = select_icc_index + 1;
        if index == search_index {
            return (self.active_tab == PreferencesDialogTab::Shortcuts)
                .then_some(&mut self.shortcut_search as &mut dyn Widget);
        }
        let cache_index = search_index + 1;
        if index == cache_index {
            return (self.active_tab == PreferencesDialogTab::Cache)
                .then_some(&mut self.cache_pane.panel as &mut dyn Widget);
        }
        if index == cache_index + 2 {
            return self.extensions.as_mut().map(|manager| &mut manager.view as &mut dyn Widget);
        }
        if index == cache_index + 3 {
            return (self.active_tab == PreferencesDialogTab::Developer)
                .then_some(&mut self.diagnostics as &mut dyn Widget);
        }
        (index == cache_index + 1).then_some(&mut self.close_button as &mut dyn Widget)
    }
}

struct ContentRow {
    text: String,
    heading: bool,
}

fn heading(text: impl Into<String>) -> ContentRow {
    ContentRow { text: text.into(), heading: true }
}

fn detail(text: impl Into<String>) -> ContentRow {
    ContentRow { text: text.into(), heading: false }
}

fn default_shortcut_sections() -> Vec<ShortcutSectionState> {
    shortcut_category_order()
        .into_iter()
        .map(|category| ShortcutSectionState {
            category,
            collapsed: !matches!(
                category,
                AppUiCommandCategory::File | AppUiCommandCategory::Edit
            ),
        })
        .collect()
}

fn shortcut_category_order() -> Vec<AppUiCommandCategory> {
    vec![
        AppUiCommandCategory::File,
        AppUiCommandCategory::Edit,
        AppUiCommandCategory::Timeline,
        AppUiCommandCategory::Transport,
        AppUiCommandCategory::View,
        AppUiCommandCategory::Window,
        AppUiCommandCategory::Workspace,
        AppUiCommandCategory::Extensions,
        AppUiCommandCategory::Help,
    ]
}

fn shortcut_category_label(category: AppUiCommandCategory) -> &'static str {
    match category {
        AppUiCommandCategory::File => "File",
        AppUiCommandCategory::Edit => "Edit",
        AppUiCommandCategory::View => "View",
        AppUiCommandCategory::Window => "Window",
        AppUiCommandCategory::Workspace => "Workspace",
        AppUiCommandCategory::Timeline => "Timeline",
        AppUiCommandCategory::Transport => "Playback",
        AppUiCommandCategory::Extensions => "Extensions",
        AppUiCommandCategory::Help => "Help",
    }
}

fn normalized_search_query(query: &str) -> String {
    query.trim().to_lowercase()
}

fn shortcut_preference_rows(overrides: &[AppUiShortcutOverride]) -> Vec<ShortcutPreferenceRow> {
    let active = active_shortcuts(overrides);
    let mut rows: Vec<_> = default_shortcuts()
        .into_iter()
        .map(|default| {
            let override_entry = overrides.iter().find(|entry| entry.id == default.id);
            let active_entry = active.iter().find(|shortcut| shortcut.id == default.id);
            let conflict_owner = active_entry
                .is_none()
                .then(|| {
                    active
                        .iter()
                        .find(|shortcut| {
                            shortcut.id != default.id && shortcut.binding == default.binding
                        })
                        .map(|shortcut| shortcut.id.to_string())
                })
                .flatten();
            let disabled = override_entry.is_some_and(|entry| entry.binding.is_none())
                || active_entry.is_none();
            let label = active_entry.map(|shortcut| shortcut.label.clone()).unwrap_or_else(|| {
                conflict_owner
                    .as_ref()
                    .map_or_else(|| "已禁用".to_owned(), |owner| format!("与 {owner} 冲突"))
            });
            let command = command_by_id(&default.id);
            let command_title = command
                .as_ref()
                .map(|command| command.title.to_owned())
                .unwrap_or_else(|| default.id.to_string());
            let category = command
                .as_ref()
                .map(|command| command.category)
                .unwrap_or(AppUiCommandCategory::Help);
            let default_label = default.label;
            let search_text = format!(
                "{} {} {} {} {}",
                default.id,
                command_title,
                label,
                default_label,
                shortcut_category_label(category)
            )
            .to_lowercase();
            ShortcutPreferenceRow {
                id: default.id.to_string(),
                command_title,
                category,
                binding_label: label,
                default_binding_label: default_label,
                overridden: override_entry.is_some(),
                disabled,
                conflict_owner,
                search_text,
            }
        })
        .collect();
    for (id, title) in super::extensions::shortcuts::entries() {
        let shortcut = active.iter().find(|s| s.id == id);
        let binding_label = shortcut.map(|s| s.label.clone()).unwrap_or_default();
        rows.push(ShortcutPreferenceRow {
            search_text: format!("{id} {title} {binding_label}").to_lowercase(),
            category: AppUiCommandCategory::Extensions,
            command_title: title,
            binding_label,
            default_binding_label: String::new(),
            overridden: overrides.iter().any(|entry| entry.id == id),
            disabled: shortcut.is_none(),
            conflict_owner: None,
            id,
        });
    }
    rows
}

fn with_alpha(mut color: Color, alpha: f32) -> Color {
    color.a *= alpha;
    color
}

fn paint_shortcut_section(
    ctx: &mut PaintContext,
    rect: Rect,
    title: &str,
    icon: Option<&VectorIcon>,
) {
    let colors = &ctx.theme.colors;
    let font_size = ctx.theme.typography.metadata.font_size;
    if let Some(icon) = icon {
        icon.paint(
            ctx,
            Rect::new(
                rect.x + 1.0,
                rect.y + (rect.height - SHORTCUT_CHEVRON_SIZE) * 0.5,
                SHORTCUT_CHEVRON_SIZE,
                SHORTCUT_CHEVRON_SIZE,
            ),
            colors.text_tertiary,
        );
    }
    ctx.encoder.draw_text(
        title,
        font_size,
        Point::new(rect.x + 20.0, rect.y + 9.0),
        colors.text_secondary,
    );
}

fn paint_shortcut_command_row(
    ctx: &mut PaintContext,
    rect: Rect,
    row: &ShortcutPreferenceRow,
    keycap_rect: Rect,
    hovered: bool,
    capture: Option<&str>,
    localizer: Option<&Localizer>,
) {
    let colors = &ctx.theme.colors;
    let action_rect = PreferencesDialog::row_action_rect(keycap_rect);
    let radius = ctx.theme.spacing.radius_sm;
    if hovered || capture.is_some() {
        ctx.encoder.draw_rect(
            rect.inset(0.0, 2.0),
            with_alpha(colors.foreground, 0.055),
            radius,
        );
    }
    let title_color = if row.disabled {
        colors.text_tertiary
    } else {
        colors.foreground
    };
    let status = if row.conflict_owner.is_some() {
        Some(localized_text(localizer, "preferences-status-conflict"))
    } else if row.overridden && !row.disabled {
        Some(localized_text(localizer, "preferences-status-custom"))
    } else {
        None
    };
    let status_width = status.as_deref().map_or(0.0, |text| keycap_text_width(text) + 12.0);
    let title_right = action_rect.x - status_width - 6.0;
    ctx.push_clip(Rect::new(
        rect.x + 10.0,
        rect.y,
        (title_right - rect.x - 10.0).max(0.0),
        rect.height,
    ));
    ctx.encoder.draw_text(
        &localized_shortcut_title(localizer, row),
        ctx.theme.typography.body.font_size,
        Point::new(rect.x + 10.0, rect.y + 11.0),
        title_color,
    );
    ctx.pop_clip();
    if let Some(status) = status
        && title_right > rect.x + 12.0
    {
        ctx.encoder.draw_text(
            &status,
            ctx.theme.typography.metadata.font_size,
            Point::new(title_right + 10.0, rect.y + 12.0),
            colors.text_tertiary,
        );
    }

    let label = capture.unwrap_or(&row.binding_label);
    let capturing = capture.is_some();
    ctx.push_clip(keycap_rect);
    paint_keycap_label(ctx, keycap_rect, label, row.disabled, capturing, localizer);
    ctx.pop_clip();

    if hovered && !capturing {
        ctx.encoder.draw_rect(action_rect, with_alpha(colors.foreground, 0.055), radius);
        let center = action_rect.center();
        for offset in [-5.0, 0.0, 5.0] {
            ctx.encoder.draw_rect(
                Rect::new(center.x + offset - 1.25, center.y - 1.25, 2.5, 2.5),
                colors.text_secondary,
                1.25,
            );
        }
    }
}

fn paint_keycap_label(
    ctx: &mut PaintContext,
    rect: Rect,
    label: &str,
    disabled: bool,
    capturing: bool,
    localizer: Option<&Localizer>,
) {
    let colors = &ctx.theme.colors;
    let radius = ctx.theme.spacing.radius_sm;
    if capturing {
        ctx.encoder.draw_rect(rect, with_alpha(colors.primary, 0.18), radius);
        ctx.encoder.draw_rect(
            rect.inset(0.75, 0.75),
            with_alpha(colors.ring, 0.55),
            radius,
        );
        let text = if label.is_empty() {
            localized_text(localizer, "preferences-capture")
        } else {
            label.to_owned()
        };
        ctx.encoder.draw_text(
            &text,
            ctx.theme.typography.metadata.font_size,
            Point::new(rect.x + SHORTCUT_KEYCAP_PADDING_X, keycap_text_y(ctx, rect)),
            colors.foreground,
        );
        return;
    }
    if disabled {
        ctx.encoder.draw_text(
            &localized_text(localizer, "preferences-unbound"),
            ctx.theme.typography.metadata.font_size,
            Point::new(rect.x + SHORTCUT_KEYCAP_PADDING_X, keycap_text_y(ctx, rect)),
            colors.text_tertiary,
        );
        return;
    }
    let mut x = rect.x;
    for (index, part) in label.split('+').enumerate() {
        if index > 0 {
            ctx.encoder.draw_text(
                "+",
                ctx.theme.typography.metadata.font_size,
                Point::new(
                    x + (SHORTCUT_KEYCAP_SEPARATOR - keycap_text_width("+")) * 0.5,
                    keycap_text_y(ctx, rect),
                ),
                colors.text_tertiary,
            );
            x += SHORTCUT_KEYCAP_SEPARATOR;
        }
        let width = keycap_part_width(part);
        let key = Rect::new(x, rect.y + 1.0, width, rect.height - 2.0);
        ctx.encoder.draw_rect(key, with_alpha(colors.foreground, 0.06), radius);
        ctx.encoder
            .draw_rect(key.inset(0.5, 0.5), with_alpha(colors.border, 0.55), radius);
        ctx.encoder.draw_text(
            part,
            ctx.theme.typography.metadata.font_size,
            Point::new(
                key.x + (width - keycap_text_width(part)) * 0.5,
                keycap_text_y(ctx, key),
            ),
            colors.text_secondary,
        );
        x += width;
    }
}

fn keycap_text_y(ctx: &PaintContext, rect: Rect) -> f32 {
    let font_size = ctx.theme.typography.metadata.font_size;
    rect.y + ((rect.height - font_size * 1.3) * 0.5).max(0.0)
}

fn keycap_text_width(part: &str) -> f32 {
    Label::new(part)
        .with_font_size(mondrian_ui_theme::current_theme().typography.metadata.font_size)
        .with_padding(0.0, 0.0)
        .measure(LayoutConstraint::LOOSE)
        .width
        .ceil()
}

fn keycap_part_width(part: &str) -> f32 {
    (keycap_text_width(part) + SHORTCUT_KEYCAP_PADDING_X * 2.0).max(SHORTCUT_KEYCAP_MIN_WIDTH)
}

fn keycap_group_width(label: &str, disabled: bool) -> f32 {
    if disabled || label == "已禁用" || label.is_empty() {
        return keycap_part_width("未绑定");
    }
    label
        .split('+')
        .enumerate()
        .map(|(i, part)| {
            keycap_part_width(part)
                + if i > 0 {
                    SHORTCUT_KEYCAP_SEPARATOR
                } else {
                    0.0
                }
        })
        .sum()
}

fn shortcut_capture_confirm_rect(viewport: Rect) -> Rect {
    Rect::new(
        viewport.x,
        viewport.y,
        viewport.width - SHORTCUT_SCROLLBAR_GAP,
        40.0,
    )
}

fn paint_shortcut_capture_prompt(
    ctx: &mut PaintContext,
    viewport: Rect,
    capture: &ShortcutCaptureState,
    model: &AppUiPreferencesModel,
    localizer: Option<&Localizer>,
) {
    let Some(pending) = capture.pending else {
        return;
    };
    let colors = &ctx.theme.colors;
    let rect = shortcut_capture_confirm_rect(viewport);
    ctx.encoder.draw_rect(
        rect,
        with_alpha(colors.popover, 0.96),
        ctx.theme.spacing.radius_md,
    );
    ctx.encoder.draw_rect(
        rect.inset(0.75, 0.75),
        with_alpha(colors.ring, 0.35),
        ctx.theme.spacing.radius_md,
    );
    let owner = capture
        .conflict_owner
        .as_ref()
        .and_then(|id| model.shortcut_rows.iter().find(|row| row.id == *id))
        .map(|row| localized_shortcut_title(localizer, row));
    let message = owner.map_or_else(
        || {
            localized_format(
                localizer,
                "preferences-confirm-binding",
                &[("binding", pending.label())],
            )
        },
        |owner| {
            localized_format(
                localizer,
                "preferences-binding-conflict",
                &[("owner", owner), ("binding", pending.label())],
            )
        },
    );
    ctx.push_clip(Rect::new(
        rect.x + 12.0,
        rect.y,
        (rect.width - 172.0).max(0.0),
        rect.height,
    ));
    ctx.encoder.draw_text(
        &message,
        ctx.theme.typography.body.font_size,
        Point::new(rect.x + 12.0, rect.y + 13.0),
        colors.foreground,
    );
    ctx.pop_clip();
    let replace = Rect::new(rect.x + rect.width - 148.0, rect.y + 8.0, 66.0, 24.0);
    let cancel = Rect::new(rect.x + rect.width - 74.0, rect.y + 8.0, 58.0, 24.0);
    for (button, label) in [
        (replace, localized_text(localizer, "preferences-replace")),
        (cancel, localized_text(localizer, "preferences-cancel")),
    ] {
        ctx.encoder.draw_rect(
            button,
            with_alpha(colors.foreground, 0.07),
            ctx.theme.spacing.radius_sm,
        );
        ctx.push_clip(button);
        ctx.encoder.draw_text(
            &label,
            ctx.theme.typography.button.font_size,
            Point::new(button.x + 16.0, button.y + 6.0),
            colors.foreground,
        );
        ctx.pop_clip();
    }
}

fn paint_shortcut_scrollbar(
    ctx: &mut PaintContext,
    viewport: Rect,
    scroll_offset: f32,
    max_scroll: f32,
) {
    if max_scroll <= 0.0 || viewport.height <= 0.0 {
        return;
    }
    let track = Rect::new(
        viewport.x + viewport.width - 3.0,
        viewport.y,
        3.0,
        viewport.height,
    );
    let content_height = viewport.height + max_scroll;
    let thumb_height = (viewport.height / content_height * viewport.height)
        .clamp(24.0_f32.min(viewport.height), viewport.height);
    let thumb_range = (viewport.height - thumb_height).max(0.0);
    let thumb_y = viewport.y + (scroll_offset / max_scroll) * thumb_range;
    ctx.encoder.draw_rect(track, ctx.theme.colors.muted, 1.5);
    ctx.encoder.draw_rect(
        Rect::new(track.x, thumb_y, track.width, thumb_height),
        ctx.theme.colors.muted_foreground,
        1.5,
    );
}

fn content_rows_for_tab(
    tab: PreferencesDialogTab,
    model: &AppUiPreferencesModel,
) -> Vec<ContentRow> {
    let locale = model.locale;
    match tab {
        PreferencesDialogTab::General => vec![
            detail(pref_text(locale, "preferences-theme-label")),
            detail(locale_message(
                model.locale,
                "preferences-language",
                "界面语言",
            )),
            detail(pref_text(locale, "preferences-waveform-label")),
            detail(pref_text(locale, "preferences-canvas-label")),
        ],
        PreferencesDialogTab::Media => vec![
            detail(pref_text(locale, "preferences-device-label")),
            detail(pref_format(
                locale,
                "preferences-sample-rate",
                &[("value", model.audio_sample_rate.clone())],
            )),
        ],
        PreferencesDialogTab::Display => {
            let mut rows = vec![
                detail(pref_text(locale, "preferences-monitor-label")),
                detail(pref_text(locale, "preferences-hdr-label")),
                heading(pref_text(locale, "preferences-icc-calibration")),
                detail(pref_text(locale, "preferences-profile-label")),
                detail(pref_text(locale, "preferences-intent-label")),
            ];
            if let Some(snapshot) = &model.display_output_snapshot {
                if let Some(blocker) = snapshot.blockers.first() {
                    rows.push(detail(blocker.description().to_string()));
                } else if let Some(warning) = snapshot.warnings.first() {
                    rows.push(detail(format!(
                        "{} · {}",
                        pref_text(locale, "preferences-warnings"),
                        warning.code.as_str()
                    )));
                }
            }
            rows
        }
        PreferencesDialogTab::Shortcuts
        | PreferencesDialogTab::Cache
        | PreferencesDialogTab::Extensions => Vec::new(),
        PreferencesDialogTab::Developer => vec![
            heading(pref_text(locale, "preferences-diagnostics")),
            detail(pref_format(
                locale,
                "preferences-runtime-diagnostics",
                &[("value", pref_value(locale, &model.runtime_diagnostics))],
            )),
            detail(pref_format(
                locale,
                "preferences-log-filter",
                &[("value", model.log_filter.clone())],
            )),
            heading(pref_text(locale, "preferences-runtime")),
            detail(pref_format(
                locale,
                "preferences-workers",
                &[("value", model.background_workers.clone())],
            )),
        ]
        .into_iter()
        .chain(display_diagnostic_rows(model))
        .collect(),
    }
}

fn display_diagnostic_rows(model: &AppUiPreferencesModel) -> Vec<ContentRow> {
    let locale = model.locale;
    let mut rows = vec![
        heading(pref_text(locale, "preferences-structured-diagnostics")),
        detail(pref_format(
            locale,
            "preferences-engine",
            &[("value", model.display_engine_name.clone())],
        )),
    ];
    let Some(snapshot) = &model.display_output_snapshot else {
        rows.push(detail(pref_text(locale, "preferences-waiting-display")));
        return rows;
    };
    rows.extend([
        detail(pref_format(
            locale,
            "preferences-display-status",
            &[
                ("status", snapshot.validation_status.to_string()),
                ("display", format!("{:?}", snapshot.display_id.name)),
                ("platform", format!("{:?}", snapshot.platform)),
            ],
        )),
        detail(format!(
            "Surface：{} / {} / {}",
            snapshot.surface_format, snapshot.surface_color_space, snapshot.surface_hdr_mode
        )),
        detail(pref_format(
            locale,
            "preferences-display-output",
            &[
                ("requested", snapshot.requested_output_color_space.clone()),
                ("resolved", snapshot.resolved_output_color_space.clone()),
                ("viewer", snapshot.requested_viewer_mode.clone()),
            ],
        )),
        detail(format!(
            "OCIO：{} / {}",
            snapshot.ocio_display.as_deref().unwrap_or("—"),
            snapshot.ocio_view.as_deref().unwrap_or("—")
        )),
        detail(format!("ICC：{}", snapshot.monitor_profile_status)),
        detail(format!("HDR：{}", snapshot.hdr_status)),
        detail(format!(
            "{}: {}",
            pref_text(locale, "preferences-warnings"),
            snapshot
                .warnings
                .iter()
                .map(|warning| warning.code.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        detail(format!(
            "{}: {}",
            pref_text(locale, "preferences-blockers"),
            snapshot
                .blockers
                .iter()
                .map(|blocker| format!("{}: {}", blocker.code(), blocker.description()))
                .collect::<Vec<_>>()
                .join(" | ")
        )),
    ]);
    rows
}

fn audio_output_device_label(
    selection: &RealtimeAudioOutputDeviceSelection,
    catalog: &AudioOutputDeviceCatalogState,
) -> String {
    localized_audio_output_device_label(AppUiLocale::ZhCn, selection, catalog)
}

fn localized_audio_output_device_label(
    locale: AppUiLocale,
    selection: &RealtimeAudioOutputDeviceSelection,
    catalog: &AudioOutputDeviceCatalogState,
) -> String {
    let suffix = pref_value(
        locale,
        match selection.access_policy() {
            mondrian_media::RealtimeAudioOutputAccessPolicy::Shared => "共享",
            mondrian_media::RealtimeAudioOutputAccessPolicy::PreferExclusive => {
                "优先独占，可回退共享"
            }
            mondrian_media::RealtimeAudioOutputAccessPolicy::RequireExclusive => "强制独占",
        },
    );
    let device_id = match selection {
        RealtimeAudioOutputDeviceSelection::SystemDefault
        | RealtimeAudioOutputDeviceSelection::SystemDefaultExclusive
        | RealtimeAudioOutputDeviceSelection::SystemDefaultPreferExclusive => None,
        RealtimeAudioOutputDeviceSelection::Specific { device_id }
        | RealtimeAudioOutputDeviceSelection::SpecificExclusive { device_id }
        | RealtimeAudioOutputDeviceSelection::SpecificPreferExclusive { device_id } => {
            Some(device_id)
        }
    };
    let base = match device_id {
        None => {
            let default_name = match catalog {
                AudioOutputDeviceCatalogState::Ready(catalog) => catalog
                    .devices
                    .iter()
                    .find(|device| device.is_system_default)
                    .map(|device| device.display_name.as_str()),
                AudioOutputDeviceCatalogState::Loading
                | AudioOutputDeviceCatalogState::Failed(_) => None,
            };
            default_name.map_or_else(
                || pref_text(locale, "preferences-system-default"),
                |name| {
                    pref_format(
                        locale,
                        "preferences-system-default-device",
                        &[("name", name.to_owned())],
                    )
                },
            )
        }
        Some(device_id) => match catalog {
            AudioOutputDeviceCatalogState::Ready(catalog) => catalog
                .devices
                .iter()
                .find(|device| device.device_id.as_ref() == Some(device_id))
                .map(|device| device.display_name.clone())
                .unwrap_or_else(|| pref_text(locale, "preferences-device-unavailable")),
            AudioOutputDeviceCatalogState::Loading => {
                pref_text(locale, "preferences-device-loading")
            }
            AudioOutputDeviceCatalogState::Failed(_) => {
                pref_text(locale, "preferences-device-failed")
            }
        },
    };
    format!("{base} · {suffix}")
}
fn monitor_output_choices(engine: &mondrian_core::ColorEngine) -> Vec<MonitorOutputChoice> {
    let mut choices = vec![MonitorOutputChoice {
        label: "跟随 Program Output".to_owned(),
        intent: MonitorOutputIntent::MatchProgramOutput,
    }];
    choices.extend(
        DisplayManagementPolicy::MONITOR_TARGETS.into_iter().filter_map(|target| {
            engine
                .output_display_view(target)
                .ok()
                .map(|(display, view)| MonitorOutputChoice {
                    label: format!("{target:?} · {display} / {view}"),
                    intent: MonitorOutputIntent::OcioDisplayView { display, view },
                })
        }),
    );
    choices
}

fn monitor_output_label(model: &AppUiPreferencesModel) -> String {
    model
        .monitor_output_choices
        .iter()
        .find(|choice| choice.intent == *model.display_management.monitor_output())
        .map(|choice| {
            if choice.intent == MonitorOutputIntent::MatchProgramOutput {
                pref_text(model.locale, "preferences-follow-program")
            } else {
                choice.label.clone()
            }
        })
        .unwrap_or_else(|| match model.display_management.monitor_output() {
            MonitorOutputIntent::MatchProgramOutput => {
                pref_text(model.locale, "preferences-follow-program")
            }
            MonitorOutputIntent::ColorSpace(color_space) => format!("{color_space:?}"),
            MonitorOutputIntent::OcioDisplayView { display, view } => pref_format(
                model.locale,
                "preferences-monitor-unavailable",
                &[("display", display.clone()), ("view", view.clone())],
            ),
        })
}

fn monitor_output_items(model: &AppUiPreferencesModel) -> Vec<MenuItem> {
    model
        .monitor_output_choices
        .iter()
        .filter_map(|choice| {
            model
                .display_management
                .with_monitor_output(choice.intent.clone())
                .ok()
                .map(|policy| {
                    MenuItem::new(
                        if choice.intent == MonitorOutputIntent::MatchProgramOutput {
                            pref_text(model.locale, "preferences-follow-program")
                        } else {
                            choice.label.clone()
                        },
                        app_shell_preferences_display_management_changed_action(policy),
                    )
                })
        })
        .collect()
}

fn monitor_output_dropdown(model: &AppUiPreferencesModel) -> Dropdown {
    Dropdown::new(monitor_output_label(model), monitor_output_items(model))
        .with_max_visible_items(10)
}

fn calibration_label(locale: AppUiLocale, calibration: &DisplayCalibrationPolicy) -> String {
    match calibration {
        DisplayCalibrationPolicy::Disabled => pref_text(locale, "preferences-calibration-disabled"),
        DisplayCalibrationPolicy::OsDefault => pref_text(locale, "preferences-os-default"),
        DisplayCalibrationPolicy::IccProfilePath(path) => Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone()),
    }
}

fn calibration_items(model: &AppUiPreferencesModel) -> Vec<MenuItem> {
    let mut policies = vec![
        (
            pref_text(model.locale, "preferences-calibration-disabled"),
            DisplayCalibrationPolicy::Disabled,
        ),
        (
            pref_text(model.locale, "preferences-os-default"),
            DisplayCalibrationPolicy::OsDefault,
        ),
    ];
    if let DisplayCalibrationPolicy::IccProfilePath(path) = model.display_management.calibration() {
        policies.push((
            pref_format(
                model.locale,
                "preferences-current-profile",
                &[(
                    "value",
                    calibration_label(model.locale, model.display_management.calibration()),
                )],
            ),
            DisplayCalibrationPolicy::IccProfilePath(path.clone()),
        ));
    }
    policies
        .into_iter()
        .filter_map(|(label, calibration)| {
            model.display_management.with_calibration(calibration).ok().map(|policy| {
                MenuItem::new(
                    label,
                    app_shell_preferences_display_management_changed_action(policy),
                )
            })
        })
        .collect()
}

fn calibration_dropdown(model: &AppUiPreferencesModel) -> Dropdown {
    Dropdown::new(
        calibration_label(model.locale, model.display_management.calibration()),
        calibration_items(model),
    )
}

fn icc_rendering_intent_index(intent: IccRenderingIntent) -> usize {
    match intent {
        IccRenderingIntent::Perceptual => 0,
        IccRenderingIntent::RelativeColorimetric => 1,
        IccRenderingIntent::Saturation => 2,
        IccRenderingIntent::AbsoluteColorimetric => 3,
    }
}

fn icc_rendering_intent_group(model: &AppUiPreferencesModel) -> SegmentedButtonGroup {
    let items = [
        ("感知", IccRenderingIntent::Perceptual),
        ("相对", IccRenderingIntent::RelativeColorimetric),
        ("饱和度", IccRenderingIntent::Saturation),
        ("绝对", IccRenderingIntent::AbsoluteColorimetric),
    ]
    .into_iter()
    .map(|(label, intent)| {
        SegmentedButtonItem::new(
            pref_value(model.locale, label),
            app_shell_preferences_display_management_changed_action(
                model.display_management.with_icc_rendering_intent(intent),
            ),
        )
    })
    .collect();
    SegmentedButtonGroup::new(
        items,
        icc_rendering_intent_index(model.display_management.icc_rendering_intent()),
    )
}

fn hdr_policy_index(mode: ViewerDisplayMode) -> usize {
    match mode {
        ViewerDisplayMode::MatchOutputColorSpace => 0,
        ViewerDisplayMode::Sdr => 1,
        ViewerDisplayMode::HdrPq => 2,
        ViewerDisplayMode::HdrHlg => 3,
    }
}

fn hdr_policy_group(model: &AppUiPreferencesModel) -> SegmentedButtonGroup {
    let items = [
        ("跟随输出", ViewerDisplayMode::MatchOutputColorSpace),
        ("SDR", ViewerDisplayMode::Sdr),
        ("PQ", ViewerDisplayMode::HdrPq),
        ("HLG", ViewerDisplayMode::HdrHlg),
    ]
    .into_iter()
    .map(|(label, mode)| {
        SegmentedButtonItem::new(
            pref_value(model.locale, label),
            app_shell_preferences_display_management_changed_action(
                model.display_management.with_viewer_mode(mode),
            ),
        )
    })
    .collect();
    SegmentedButtonGroup::new(
        items,
        hdr_policy_index(model.display_management.viewer_mode()),
    )
}

fn audio_output_device_dropdown(model: &AppUiPreferencesModel) -> Dropdown {
    Dropdown::new(
        localized_audio_output_device_label(
            model.locale,
            &model.audio_output_device_selection,
            &model.audio_output_device_catalog,
        ),
        audio_output_device_items(model),
    )
    .with_max_visible_items(10)
}

fn localized_text(localizer: Option<&Localizer>, id: &str) -> String {
    localizer.map(|localizer| localizer.text(id)).unwrap_or_else(|| id.to_owned())
}

fn localized_format(localizer: Option<&Localizer>, id: &str, values: &[(&str, String)]) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    for (key, value) in values {
        args.set(*key, value.as_str());
    }
    localizer
        .map(|localizer| localizer.format(id, Some(&args)))
        .unwrap_or_else(|| id.to_owned())
}

fn localized_shortcut_title(localizer: Option<&Localizer>, row: &ShortcutPreferenceRow) -> String {
    if row.category == AppUiCommandCategory::Extensions {
        return extension_title(localizer.map(Localizer::locale), row);
    }
    let id = match row.id.as_str() {
        "file.import_media" => "file-dialog-import-media".to_owned(),
        "timeline.create_basic_title" => "timeline-menu-create-title".to_owned(),
        _ => format!("command-{}", row.id.replace('.', "-")),
    };
    let text = localized_text(localizer, &id);
    if text == id {
        row.command_title.clone()
    } else {
        text.trim_end_matches("...").trim_end_matches('…').to_owned()
    }
}

fn pref_text(locale: AppUiLocale, id: &str) -> String {
    locale_message(locale, id, id)
}

fn pref_format(locale: AppUiLocale, id: &str, values: &[(&str, String)]) -> String {
    localized_format(Localizer::new(locale).ok().as_ref(), id, values)
}

// Only use for known legacy settings/status labels, never names, paths or device titles.
fn pref_value(locale: AppUiLocale, value: &str) -> String {
    let id = match value {
        "跟随系统" => "preferences-system",
        "深色" => "preferences-dark",
        "浅色" => "preferences-light",
        "已启用" => "preferences-enabled",
        "已禁用" => "preferences-disabled",
        "未打开项目" => "preferences-no-project",
        "没有活动序列" => "preferences-no-sequence",
        "未选择" => "preferences-not-selected",
        "跟踪已启用" => "preferences-tracing",
        "整个序列" => "preferences-range-entire",
        "序列入点/出点" => "preferences-range-in-out",
        "工作区域" => "preferences-range-work",
        "共享" => "preferences-shared",
        "优先独占，可回退共享" => "preferences-prefer-exclusive",
        "强制独占" => "preferences-require-exclusive",
        "系统默认" => "preferences-system-default",
        "已选设备当前不可用" => "preferences-device-unavailable",
        "正在确认已选设备…" => "preferences-device-loading",
        "无法确认已选设备" => "preferences-device-failed",
        "跟随 Program Output" => "preferences-follow-program",
        "关闭" => "preferences-calibration-disabled",
        "操作系统默认" => "preferences-os-default",
        "感知" => "preferences-perceptual",
        "相对" => "preferences-relative",
        "饱和度" => "preferences-saturation",
        "绝对" => "preferences-absolute",
        "跟随输出" => "preferences-follow-output",
        "刷新设备列表" => "preferences-refresh-devices",
        "正在发现输出设备…" => "preferences-discover-devices",
        "整流" => "preferences-waveform-rectified",
        "完整" => "preferences-waveform-full",
        "棋盘格" => "preferences-canvas-checkerboard",
        "黑色" => "preferences-canvas-black",
        "编辑" => "command-workspace-editing",
        "调色" => "command-workspace-color",
        "音频" => "command-workspace-audio",
        "合成" => "command-workspace-compositing",
        _ => return value.to_owned(),
    };
    pref_text(locale, id)
}

fn extension_title(locale: Option<AppUiLocale>, row: &ShortcutPreferenceRow) -> String {
    let owner = row.id.split_once('#').map_or(row.id.as_str(), |(owner, _)| owner);
    let title = locale
        .and_then(|locale| super::extensions::contribution_label(locale, &row.id))
        .unwrap_or_else(|| row.command_title.clone());
    format!("{title} · {owner}")
}

fn locale_message(locale: AppUiLocale, id: &str, fallback: &str) -> String {
    Localizer::new(locale)
        .map(|localizer| {
            let text = localizer.text(id);
            if text == id {
                fallback.to_owned()
            } else {
                text
            }
        })
        .unwrap_or_else(|_| fallback.to_owned())
}

fn locale_label(model: &AppUiPreferencesModel) -> String {
    let (id, fallback) = match model.locale_preference {
        AppUiLocalePreference::Pack(tag) => {
            return super::extensions::languages()
                .into_iter()
                .find(|(id, _)| *id == tag)
                .map_or_else(|| format!("{} (—)", tag.as_str()), |(_, label)| label)
        }
        AppUiLocalePreference::System => ("preferences-language-system", "跟随系统"),
        AppUiLocalePreference::ZhCn => ("preferences-language-zh-cn", "简体中文"),
        AppUiLocalePreference::EnUs => ("preferences-language-en-us", "English"),
        AppUiLocalePreference::Pseudo => ("preferences-language-pseudo", "伪语言（布局检查）"),
    };
    locale_message(model.locale, id, fallback)
}

fn locale_items(model: &AppUiPreferencesModel) -> Vec<MenuItem> {
    [
        (
            AppUiLocalePreference::System,
            "preferences-language-system",
            "跟随系统",
        ),
        (
            AppUiLocalePreference::ZhCn,
            "preferences-language-zh-cn",
            "简体中文",
        ),
        (
            AppUiLocalePreference::EnUs,
            "preferences-language-en-us",
            "English",
        ),
        (
            AppUiLocalePreference::Pseudo,
            "preferences-language-pseudo",
            "伪语言（布局检查）",
        ),
    ]
    .into_iter()
    .map(|(preference, id, fallback)| {
        MenuItem::new(
            locale_message(model.locale, id, fallback),
            app_shell_preferences_locale_changed_action(preference),
        )
        .checked(preference == model.locale_preference)
    })
    .chain(
        super::extensions::languages().into_iter().map(|(tag, name)| {
            let preference = AppUiLocalePreference::Pack(tag);
            MenuItem::new(
                format!("{name} ({})", tag.as_str()),
                app_shell_preferences_locale_changed_action(preference),
            )
            .checked(preference == model.locale_preference)
        }),
    )
    .collect()
}

fn locale_dropdown(model: &AppUiPreferencesModel) -> Dropdown {
    Dropdown::new(locale_label(model), locale_items(model))
}

fn audio_output_device_items(model: &AppUiPreferencesModel) -> Vec<MenuItem> {
    let default_choices = [
        (
            pref_text(model.locale, "preferences-default-shared"),
            RealtimeAudioOutputDeviceSelection::SystemDefault,
        ),
        (
            pref_text(model.locale, "preferences-default-prefer-exclusive"),
            RealtimeAudioOutputDeviceSelection::SystemDefaultPreferExclusive,
        ),
        (
            pref_text(model.locale, "preferences-default-require-exclusive"),
            RealtimeAudioOutputDeviceSelection::SystemDefaultExclusive,
        ),
    ];
    let mut items = default_choices
        .into_iter()
        .map(|(label, selection)| {
            let checked = model.audio_output_device_selection == selection;
            MenuItem::new(
                label,
                app_shell_preferences_audio_output_device_changed_action(selection),
            )
            .checked(checked)
        })
        .collect::<Vec<_>>();
    match &model.audio_output_device_catalog {
        AudioOutputDeviceCatalogState::Loading => {
            items.push(MenuItem::inert(pref_text(
                model.locale,
                "preferences-discover-devices",
            )));
        }
        AudioOutputDeviceCatalogState::Failed(detail) => {
            items.push(MenuItem::inert(pref_format(
                model.locale,
                "preferences-device-discovery-failed",
                &[("detail", detail.clone())],
            )));
        }
        AudioOutputDeviceCatalogState::Ready(catalog) => {
            items.extend(selectable_audio_output_device_items(
                model.locale,
                catalog,
                &model.audio_output_device_selection,
            ));
        }
    }
    items.push(MenuItem::separator());
    items.push(MenuItem::new(
        pref_text(model.locale, "preferences-refresh-devices"),
        app_shell_preferences_refresh_audio_output_devices_action(),
    ));
    use mondrian_core::AudioChannelLayout as Layout;
    let layouts = [
        (Layout::Mono, "sequence-audio-mono"),
        (Layout::Stereo, "sequence-audio-stereo"),
        (Layout::Surround51Side, "preferences-monitoring-5-1-side"),
        (Layout::Surround51Back, "preferences-monitoring-5-1-back"),
        (Layout::Surround71, "preferences-monitoring-7-1"),
    ];
    items.push(MenuItem::submenu(
        pref_text(model.locale, "preferences-audio-monitoring-layout"),
        layouts
            .into_iter()
            .map(|(layout, label)| {
                MenuItem::new(
                    pref_text(model.locale, label),
                    app_shell_preferences_audio_output_layout_changed_action(layout),
                )
                .checked(layout == model.audio_output_layout)
            })
            .collect(),
    ));
    items
}

fn selectable_audio_output_device_items(
    locale: AppUiLocale,
    catalog: &RealtimeAudioOutputDeviceCatalog,
    selection: &RealtimeAudioOutputDeviceSelection,
) -> Vec<MenuItem> {
    catalog
        .devices
        .iter()
        .flat_map(|device| {
            let Some(device_id) = device.device_id.clone() else {
                return vec![MenuItem::inert(pref_format(
                    locale,
                    "preferences-device-no-identity",
                    &[("name", device.display_name.clone())],
                ))];
            };
            let choices = [
                (
                    format!(
                        "{} · {}",
                        device.display_name,
                        pref_text(locale, "preferences-shared")
                    ),
                    RealtimeAudioOutputDeviceSelection::Specific { device_id: device_id.clone() },
                ),
                (
                    format!(
                        "{} · {}",
                        device.display_name,
                        pref_text(locale, "preferences-prefer-exclusive")
                    ),
                    RealtimeAudioOutputDeviceSelection::SpecificPreferExclusive {
                        device_id: device_id.clone(),
                    },
                ),
                (
                    format!(
                        "{} · {}",
                        device.display_name,
                        pref_text(locale, "preferences-require-exclusive")
                    ),
                    RealtimeAudioOutputDeviceSelection::SpecificExclusive { device_id },
                ),
            ];
            choices
                .into_iter()
                .map(|(label, candidate)| {
                    let checked = selection == &candidate;
                    MenuItem::new(
                        label,
                        app_shell_preferences_audio_output_device_changed_action(candidate),
                    )
                    .checked(checked)
                })
                .collect()
        })
        .collect()
}
fn enabled_label(enabled: bool) -> String {
    if enabled { "已启用" } else { "已禁用" }.to_owned()
}

fn waveform_display_label(mode: WaveformDisplay) -> &'static str {
    match mode {
        WaveformDisplay::BottomAligned => "整流",
        WaveformDisplay::Centered => "完整",
    }
}

fn viewer_canvas_background_label(background: ViewerCanvasBackground) -> &'static str {
    match background {
        ViewerCanvasBackground::Checkerboard => "棋盘格",
        ViewerCanvasBackground::Black => "黑色",
    }
}

fn export_range_label(range: TimelineExportRange) -> &'static str {
    match range {
        TimelineExportRange::EntireSequence => "整个序列",
        TimelineExportRange::SequenceInOut => "序列入点/出点",
        TimelineExportRange::WorkArea { .. } => "工作区域",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    use mondrian_editor_state::Action;
    use mondrian_ui_core::widget::EventRequests;

    use crate::app::ui_actions::{
        PreferencesAudioOutputDevicePayload, PreferencesShortcutPayload,
        PreferencesShortcutReboundPayload, APP_SHELL_CLOSE_MODAL, APP_SHELL_NAMESPACE,
        APP_SHELL_PREFERENCES_AUDIO_OUTPUT_DEVICE_CHANGED, APP_SHELL_PREFERENCES_SHORTCUT_DISABLED,
        APP_SHELL_PREFERENCES_SHORTCUT_REBOUND, APP_SHELL_PREFERENCES_SHORTCUT_RESET,
        APP_SHELL_PREFERENCES_TAB_CHANGED, APP_SHELL_PREFERENCES_THEME_CHANGED,
    };
    use crate::app_ui::test_utils::{
        event_ctx, expected_shortcut, DummyFocus, DummyShortcut, DummyTooltip,
    };

    fn click(dialog: &mut PreferencesDialog, ctx: &mut EventContext<'_>, position: Point) {
        let down = dialog.event(
            &UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            ctx,
        );
        let up = dialog.event(
            &UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            ctx,
        );
        assert!(
            down == EventResult::Handled || up == EventResult::Handled,
            "click at {position:?} was ignored"
        );
    }

    fn command_row_rect(dialog: &PreferencesDialog, id: &str) -> Rect {
        dialog
            .shortcut_layout_rows
            .iter()
            .find_map(|row| match &row.kind {
                ShortcutLayoutRowKind::Command { id: row_id } if row_id == id => Some(row.rect),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing visible shortcut command row {id}"))
    }

    fn shortcut_keycap_center(dialog: &PreferencesDialog, id: &str) -> Point {
        let row = dialog.find_shortcut_row(id).expect("shortcut row");
        dialog
            .row_keycap_rect(
                command_row_rect(dialog, id),
                &row.binding_label,
                row.disabled,
            )
            .center()
    }

    fn shortcut_action_center(dialog: &PreferencesDialog, id: &str) -> Point {
        PreferencesDialog::row_action_rect(shortcut_keycap_rect(dialog, id)).center()
    }

    fn shortcut_keycap_rect(dialog: &PreferencesDialog, id: &str) -> Rect {
        let row = dialog.find_shortcut_row(id).expect("shortcut row");
        dialog.row_keycap_rect(
            command_row_rect(dialog, id),
            &row.binding_label,
            row.disabled,
        )
    }

    fn shortcut_action_menu_item_point(
        dialog: &PreferencesDialog,
        id: &str,
        index: usize,
    ) -> Point {
        let anchor = dialog.action_menu_anchor_for(id).expect("action menu anchor");
        Point::new(anchor.x + 20.0, anchor.y + 10.0 + index as f32 * 28.0)
    }

    fn hover(dialog: &mut PreferencesDialog, ctx: &mut EventContext<'_>, position: Point) {
        dialog.event(
            &UiEvent::MouseMove { position, modifiers: Modifiers::none() },
            ctx,
        );
    }

    #[test]
    fn preferences_dialog_defaults_to_general() {
        let mut dialog = PreferencesDialog::new();
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));

        assert_eq!(dialog.active_tab(), PreferencesDialogTab::General);
        assert!(dialog.child_count() > PreferencesDialogTab::ALL.len());
        assert_eq!(
            dialog.measure(LayoutConstraint::LOOSE),
            Size::new(CARD_WIDTH, CARD_HEIGHT)
        );
    }

    #[test]
    fn preferences_interactive_child_slots_stay_stable_across_tabs() {
        let mut dialog = PreferencesDialog::new();
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));

        let theme_index = PreferencesDialogTab::ALL.len();
        let locale_index = theme_index + 1;
        let waveform_index = locale_index + 1;
        let viewer_background_index = waveform_index + 1;
        let audio_output_device_index = viewer_background_index + 1;
        let monitor_output_index = audio_output_device_index + 1;
        let calibration_index = monitor_output_index + 1;
        let icc_intent_index = calibration_index + 1;
        let hdr_policy_index = icc_intent_index + 1;
        let select_icc_index = hdr_policy_index + 1;
        let search_index = select_icc_index + 1;
        let cache_index = search_index + 1;
        let close_index = cache_index + 1;
        let close_id = dialog.close_button.id();

        assert_eq!(dialog.child_count(), PREFERENCES_INTERACTIVE_CHILD_COUNT);
        assert!(dialog.child(theme_index).is_some());
        assert!(dialog.child(locale_index).is_some());
        assert!(dialog.child(waveform_index).is_some());
        assert!(dialog.child(viewer_background_index).is_some());
        assert!(dialog.child(audio_output_device_index).is_none());
        assert!(dialog.child(monitor_output_index).is_none());
        assert!(dialog.child(calibration_index).is_none());
        assert!(dialog.child(icc_intent_index).is_none());
        assert!(dialog.child(hdr_policy_index).is_none());
        assert!(dialog.child(select_icc_index).is_none());
        assert!(dialog.child(search_index).is_none());
        assert!(dialog.child(cache_index).is_none());
        assert_eq!(dialog.child(close_index).map(Widget::id), Some(close_id));
        let close = dialog.child(close_index).expect("close child");
        assert!(close.can_focus());
        assert_eq!(
            close.accessibility().and_then(|node| node.name),
            Some("关闭".to_owned())
        );

        dialog.set_active_tab(PreferencesDialogTab::Media);
        assert_eq!(dialog.child_count(), PREFERENCES_INTERACTIVE_CHILD_COUNT);
        assert!(dialog.child(theme_index).is_none());
        assert!(dialog.child(locale_index).is_none());
        assert!(dialog.child(waveform_index).is_none());
        assert!(dialog.child(viewer_background_index).is_none());
        assert!(dialog.child(audio_output_device_index).is_some());
        assert!(dialog.child(monitor_output_index).is_none());
        assert!(dialog.child(calibration_index).is_none());
        assert!(dialog.child(icc_intent_index).is_none());
        assert!(dialog.child(hdr_policy_index).is_none());
        assert!(dialog.child(select_icc_index).is_none());
        assert!(dialog.child(search_index).is_none());
        assert!(dialog.child(cache_index).is_none());
        assert_eq!(dialog.child(close_index).map(Widget::id), Some(close_id));
        assert!(dialog.child(close_index).expect("close child").can_focus());

        dialog.set_active_tab(PreferencesDialogTab::Display);
        assert_eq!(dialog.child_count(), PREFERENCES_INTERACTIVE_CHILD_COUNT);
        assert!(dialog.child(theme_index).is_none());
        assert!(dialog.child(waveform_index).is_none());
        assert!(dialog.child(viewer_background_index).is_none());
        assert!(dialog.child(audio_output_device_index).is_none());
        assert!(dialog.child(monitor_output_index).is_some());
        assert!(dialog.child(calibration_index).is_some());
        assert!(dialog.child(icc_intent_index).is_some());
        assert!(dialog.child(hdr_policy_index).is_some());
        assert!(dialog.child(select_icc_index).is_some());
        assert!(dialog.child(search_index).is_none());
        assert!(dialog.child(cache_index).is_none());
        assert_eq!(dialog.child(close_index).map(Widget::id), Some(close_id));
        assert!(dialog.child(close_index).expect("close child").can_focus());

        dialog.set_active_tab(PreferencesDialogTab::Shortcuts);
        assert_eq!(dialog.child_count(), PREFERENCES_INTERACTIVE_CHILD_COUNT);
        assert!(dialog.child(theme_index).is_none());
        assert!(dialog.child(waveform_index).is_none());
        assert!(dialog.child(viewer_background_index).is_none());
        assert!(dialog.child(audio_output_device_index).is_none());
        assert!(dialog.child(monitor_output_index).is_none());
        assert!(dialog.child(calibration_index).is_none());
        assert!(dialog.child(icc_intent_index).is_none());
        assert!(dialog.child(hdr_policy_index).is_none());
        assert!(dialog.child(select_icc_index).is_none());
        assert!(dialog.child(search_index).is_some());
        assert!(dialog.child(cache_index).is_none());
        assert_eq!(dialog.child(close_index).map(Widget::id), Some(close_id));
        assert!(dialog.child(close_index).expect("close child").can_focus());

        dialog.set_active_tab(PreferencesDialogTab::Cache);
        assert_eq!(dialog.child_count(), PREFERENCES_INTERACTIVE_CHILD_COUNT);
        for index in theme_index..cache_index {
            assert!(dialog.child(index).is_none());
        }
        assert_eq!(
            dialog.child(cache_index).map(Widget::id),
            Some(dialog.cache_pane.panel.id())
        );
        assert_eq!(dialog.child(close_index).map(Widget::id), Some(close_id));
        assert!(dialog.child(close_index).expect("close child").can_focus());
    }

    #[test]
    fn locale_switch_preserves_search_selection_tab_and_pending_shortcut() {
        let mut dialog = PreferencesDialog::with_model_and_tab(
            AppUiPreferencesModel::default(),
            PreferencesDialogTab::Shortcuts,
        );
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let actions = RefCell::new(Vec::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );
        let search = Point::new(
            dialog.shortcut_viewport.x + 20.0,
            dialog.shortcut_viewport.y - 30.0,
        );
        click(&mut dialog, &mut ctx, search);
        dialog.event(&UiEvent::TextInput("save".into()), &mut ctx);
        dialog.shortcut_search.select_all();
        let search_id = dialog.shortcut_search.id();
        let selection = dialog.shortcut_search.selection_byte_range();
        let dropdown_id = dialog.locale_dropdown.id();
        let mut model = dialog.model.clone();
        model.set_locale_preference(AppUiLocalePreference::EnUs, None);
        dialog.set_model(model);
        assert!(dialog.shortcut_search.is_focused());
        assert_eq!(dialog.shortcut_search.selection_byte_range(), selection);
        let keycap = shortcut_keycap_center(&dialog, "file.save_project");
        click(&mut dialog, &mut ctx, keycap);
        dialog.event(
            &UiEvent::KeyDown {
                key: KeyCode::I,
                modifiers: Modifiers { ctrl: true, alt: true, shift: false, meta: false },
            },
            &mut ctx,
        );
        let capture = dialog.shortcut_capture.clone().expect("pending capture");
        assert!(capture.pending.is_some());
        // Clicking a keycap already clears the input selection; locale changes must preserve
        // the editor state that exists after that interaction.
        let selection = dialog.shortcut_search.selection_byte_range();
        let sections: Vec<_> =
            dialog.shortcut_sections.iter().map(|s| (s.category, s.collapsed)).collect();
        for preference in [
            AppUiLocalePreference::EnUs,
            AppUiLocalePreference::Pseudo,
            AppUiLocalePreference::ZhCn,
        ] {
            let mut model = dialog.model.clone();
            model.set_locale_preference(preference, None);
            dialog.set_model(model);
            assert_eq!(dialog.active_tab(), PreferencesDialogTab::Shortcuts);
            assert_eq!(dialog.shortcut_search.id(), search_id);
            assert_eq!(dialog.locale_dropdown.id(), dropdown_id);
            assert_eq!(dialog.shortcut_search.text(), "save");
            assert_eq!(dialog.shortcut_search_query, "save");
            assert_eq!(dialog.shortcut_search.selection_byte_range(), selection);
            assert_eq!(dialog.shortcut_capture.as_ref(), Some(&capture));
            assert_eq!(
                dialog
                    .shortcut_sections
                    .iter()
                    .map(|s| (s.category, s.collapsed))
                    .collect::<Vec<_>>(),
                sections
            );
            assert!(dialog.find_shortcut_row("file.save_project").is_some());
        }
        dialog.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(actions.borrow().len(), 1);
        match &actions.borrow()[0] {
            Action::Custom { name, payload, .. } => {
                assert_eq!(name, APP_SHELL_PREFERENCES_SHORTCUT_REBOUND);
                let payload: PreferencesShortcutReboundPayload =
                    serde_json::from_value(payload.clone()).expect("payload");
                assert_eq!(payload.id, "file.save_project");
                assert_eq!(payload.key, "I");
                assert!(payload.ctrl && payload.alt);
            }
            action => panic!("unexpected action: {action:?}"),
        }
    }

    #[test]
    fn translated_preferences_text_is_clipped_within_its_layout_region() {
        use mondrian_ui_renderer::command::{DrawCommand, DrawEncoder};
        let theme = ThemePreset::Dark.build();
        for locale in [AppUiLocale::EnUs, AppUiLocale::Pseudo] {
            for tab in PreferencesDialogTab::ALL {
                for width in [CARD_MIN_WIDTH, CARD_WIDTH] {
                    let model = AppUiPreferencesModel { locale, ..Default::default() };
                    let mut dialog = PreferencesDialog::with_model_and_tab(model, tab);
                    dialog.layout(Rect::new(0.0, 0.0, width + 48.0, 700.0));
                    if tab == PreferencesDialogTab::Shortcuts {
                        dialog.shortcut_capture = Some(ShortcutCaptureState {
                            id: "file.save_project".into(),
                            pending: Some(AppUiShortcutBinding {
                                key: AppUiShortcutKey::O,
                                ctrl: true,
                                alt: false,
                                shift: false,
                                meta: false,
                            }),
                            conflict_owner: Some("file.open_project".into()),
                        });
                    }
                    let mut encoder = DrawEncoder::new();
                    dialog.paint(&mut PaintContext {
                        encoder: &mut encoder,
                        theme: &theme,
                        pixels_per_point: 1.0,
                        clip_rect: dialog.bounds,
                    });
                    let commands = encoder.finish();
                    let mut clips = Vec::new();
                    let mut texts = Vec::new();
                    for command in commands {
                        match command {
                            DrawCommand::PushClip { bounds } => clips.push(bounds),
                            DrawCommand::PopClip => {
                                clips.pop().expect("balanced clips");
                            }
                            DrawCommand::Text { text, .. } => {
                                let clip = clips.last().expect("every translated text has a clip");
                                assert!(clip.width >= 0.0 && clip.height >= 0.0);
                                assert!(
                                    clip.x >= dialog.card.x
                                        && clip.x + clip.width
                                            <= dialog.card.x + dialog.card.width + 1.0,
                                    "{text}: {clip:?}"
                                );
                                assert!(
                                    clip.y >= dialog.card.y
                                        && clip.y + clip.height
                                            <= dialog.card.y + dialog.card.height + 1.0,
                                    "{text}: {clip:?}"
                                );
                                if text.contains("Confirm binding") || text.contains("Used by") {
                                    assert!(
                                        clip.x + clip.width
                                            <= dialog.shortcut_viewport.x
                                                + dialog.shortcut_viewport.width
                                                - 160.0
                                    );
                                }
                                texts.push(text);
                            }
                            _ => {}
                        }
                    }
                    assert!(clips.is_empty());
                    if locale == AppUiLocale::EnUs {
                        assert_eq!(
                            dialog
                                .close_button
                                .accessibility()
                                .and_then(|node| node.name)
                                .as_deref(),
                            Some("Close")
                        );
                        assert!(!texts.iter().any(|text| text.contains("已禁用")
                            || text.contains("确认绑定")
                            || text.contains("重置")));
                    } else {
                        assert!(texts.iter().any(|text| text.starts_with('⟦')));
                    }
                }
            }
        }
    }

    #[test]
    fn language_selection_reprojects_dropdown_without_replacing_widget_identity() {
        let mut dialog = PreferencesDialog::new();
        let dropdown_id = dialog.locale_dropdown.id();
        let english_action =
            app_shell_preferences_locale_changed_action(AppUiLocalePreference::EnUs);
        let mut model = dialog.model().clone();
        model.set_locale_preference(AppUiLocalePreference::EnUs, Some("zh-CN"));
        dialog.set_model(model);

        assert_eq!(dialog.locale_dropdown.id(), dropdown_id);
        assert_eq!(
            dialog.locale_dropdown.checked_for_action(&english_action),
            Some(true)
        );
        assert_eq!(locale_label(dialog.model()), "English");
        assert!(dialog.content_labels.iter().any(|label| label.text() == "Interface language"));
    }

    #[test]
    fn preferences_tab_click_moves_focus_to_clicked_tab_button() {
        struct RecordingFocus {
            focused: Option<WidgetId>,
        }

        impl mondrian_ui_core::FocusManager for RecordingFocus {
            fn focused_widget(&self) -> Option<WidgetId> {
                self.focused
            }

            fn focused_panel(&self) -> Option<mondrian_editor_state::state::PanelKind> {
                None
            }

            fn request_focus(&mut self, widget: WidgetId) {
                self.focused = Some(widget);
            }

            fn release_focus(&mut self, widget: WidgetId) {
                if self.focused == Some(widget) {
                    self.focused = None;
                }
            }

            fn clear_focus(&mut self) {
                self.focused = None;
            }
        }

        let mut dialog = PreferencesDialog::new();
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let media_button_id = dialog.nav_buttons[1].id();
        let close_button_id = dialog.close_button.id();
        let content = dialog.surface.content_rect(dialog.card);
        let media_point = Rect::new(
            dialog.card.x + SIDEBAR_PADDING,
            content.y + NAV_BUTTON_HEIGHT + NAV_BUTTON_GAP,
            NAV_WIDTH,
            NAV_BUTTON_HEIGHT,
        )
        .center();
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = RecordingFocus { focused: Some(dialog.theme_group.id()) };
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let mut ctx = EventContext {
            focus: &mut focus,
            shortcut: &mut shortcut,
            tooltip: &mut tooltip,
            dispatch: &dispatch,
            platform: &mondrian_platform::NoopPlatformService,
            requests: &mut requests,
        };

        assert_eq!(
            dialog.event(
                &UiEvent::MouseDown {
                    position: media_point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(ctx.focus.focused_widget(), Some(media_button_id));
        assert_ne!(ctx.focus.focused_widget(), Some(close_button_id));
    }

    #[test]
    fn preferences_dialog_rebuilds_shortcut_rows_from_registry() {
        let dialog = PreferencesDialog::with_model_and_tab(
            AppUiPreferencesModel::default(),
            PreferencesDialogTab::Shortcuts,
        );

        assert_eq!(dialog.active_tab(), PreferencesDialogTab::Shortcuts);
        assert!(dialog.content_labels.is_empty());
        assert!(dialog.shortcut_layout_rows.iter().any(|row| matches!(
            row.kind,
            ShortcutLayoutRowKind::Section { category: AppUiCommandCategory::File, .. }
        )));
        assert!(dialog.shortcut_layout_rows.iter().any(
            |row| matches!(&row.kind, ShortcutLayoutRowKind::Command { id } if id == "file.save_project")
        ));
    }

    #[test]
    fn preferences_shortcut_rows_show_command_titles_not_debug_actions() {
        let model = AppUiPreferencesModel::default();

        assert!(model
            .shortcut_rows
            .iter()
            .any(|row| row.id == "file.new_project" && row.command_title == "新建项目"));
        assert!(
            model.shortcut_rows.iter().all(|row| !row.command_title.contains("Custom")
                && !row.command_title.contains("namespace")),
            "shortcut preference rows should not expose internal Action debug formatting"
        );
    }

    #[test]
    fn preferences_shortcut_rows_use_active_overrides() {
        let overrides =
            vec![AppUiShortcutOverride { id: "panel.inspector".to_owned(), binding: None }];
        let model = AppUiPreferencesModel::from_app_state_with_shortcut_overrides(
            &AppState::new(),
            WorkspacePreset::Editing,
            ThemePreference::Dark,
            ThemePreset::Dark,
            &overrides,
            WaveformDisplay::BottomAligned,
            ViewerCanvasBackground::Checkerboard,
        );

        let inspector = model
            .shortcut_rows
            .iter()
            .find(|row| row.id == "panel.inspector")
            .expect("inspector shortcut row");
        assert_eq!(inspector.binding_label, "已禁用");
        assert!(inspector.disabled);
        assert_eq!(inspector.conflict_owner, None);
        assert!(inspector.overridden);
        let expected = expected_shortcut("Ctrl+S");
        assert!(model
            .shortcut_rows
            .iter()
            .any(|row| row.id == "file.save_project" && row.binding_label == expected));
    }

    #[test]
    fn preferences_shortcut_rows_hide_bindings_taken_by_overrides() {
        let overrides = vec![AppUiShortcutOverride {
            id: "file.save_project".to_owned(),
            binding: Some(crate::app_ui::shortcuts::AppUiShortcutBinding {
                key: AppUiShortcutKey::O,
                ctrl: true,
                alt: false,
                shift: false,
                meta: false,
            }),
        }];
        let model = AppUiPreferencesModel::from_app_state_with_shortcut_overrides(
            &AppState::new(),
            WorkspacePreset::Editing,
            ThemePreference::Dark,
            ThemePreset::Dark,
            &overrides,
            WaveformDisplay::BottomAligned,
            ViewerCanvasBackground::Checkerboard,
        );

        let save = model
            .shortcut_rows
            .iter()
            .find(|row| row.id == "file.save_project")
            .expect("save row");
        let open = model
            .shortcut_rows
            .iter()
            .find(|row| row.id == "file.open_project")
            .expect("open row");

        let expected = expected_shortcut("Ctrl+O");
        assert_eq!(save.binding_label, expected);
        assert!(!save.disabled);
        assert!(save.overridden);
        assert_eq!(open.binding_label, "与 file.save_project 冲突");
        assert!(open.disabled);
        assert!(!open.overridden);
        assert_eq!(open.conflict_owner.as_deref(), Some("file.save_project"));
    }

    #[test]
    fn preferences_shortcut_action_menu_dispatches_disable_and_reset_actions() {
        let overrides = vec![AppUiShortcutOverride {
            id: "file.save_project".to_owned(),
            binding: Some(crate::app_ui::shortcuts::AppUiShortcutBinding {
                key: crate::app_ui::shortcuts::AppUiShortcutKey::S,
                ctrl: true,
                alt: true,
                shift: false,
                meta: false,
            }),
        }];
        let model = AppUiPreferencesModel::from_app_state_with_shortcut_overrides(
            &AppState::new(),
            WorkspacePreset::Editing,
            ThemePreference::Dark,
            ThemePreset::Dark,
            &overrides,
            WaveformDisplay::BottomAligned,
            ViewerCanvasBackground::Checkerboard,
        );
        let mut dialog =
            PreferencesDialog::with_model_and_tab(model, PreferencesDialogTab::Shortcuts);
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let actions = RefCell::new(Vec::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        let action = shortcut_action_center(&dialog, "file.save_project");
        hover(&mut dialog, &mut ctx, action);
        click(&mut dialog, &mut ctx, action);
        let disable_point = shortcut_action_menu_item_point(&dialog, "file.save_project", 1);
        click(&mut dialog, &mut ctx, disable_point);

        hover(&mut dialog, &mut ctx, action);
        click(&mut dialog, &mut ctx, action);
        let reset_point = shortcut_action_menu_item_point(&dialog, "file.save_project", 0);
        click(&mut dialog, &mut ctx, reset_point);

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 2);
        match &recorded[0] {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_PREFERENCES_SHORTCUT_DISABLED);
                let payload: PreferencesShortcutPayload =
                    serde_json::from_value(payload.clone()).unwrap();
                assert_eq!(payload.id, "file.save_project");
            }
            other => panic!("expected shortcut disabled action, got {other:?}"),
        }
        match &recorded[1] {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_PREFERENCES_SHORTCUT_RESET);
                let payload: PreferencesShortcutPayload =
                    serde_json::from_value(payload.clone()).unwrap();
                assert_eq!(payload.id, "file.save_project");
            }
            other => panic!("expected shortcut reset action, got {other:?}"),
        }
    }

    #[test]
    fn preferences_shortcut_rebind_captures_next_keydown() {
        let mut dialog = PreferencesDialog::with_model_and_tab(
            AppUiPreferencesModel::default(),
            PreferencesDialogTab::Shortcuts,
        );
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let actions = RefCell::new(Vec::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        let keycap = shortcut_keycap_center(&dialog, "file.save_project");
        click(&mut dialog, &mut ctx, keycap);
        assert_eq!(
            dialog.event(
                &UiEvent::KeyDown {
                    key: KeyCode::I,
                    modifiers: Modifiers { ctrl: true, alt: true, shift: false, meta: false },
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert!(
            actions.borrow().is_empty(),
            "shortcut capture should wait for Enter confirmation"
        );
        assert_eq!(
            dialog.event(
                &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 1);
        match &recorded[0] {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_PREFERENCES_SHORTCUT_REBOUND);
                let payload: PreferencesShortcutReboundPayload =
                    serde_json::from_value(payload.clone()).unwrap();
                assert_eq!(payload.id, "file.save_project");
                assert_eq!(payload.key, "I");
                assert!(payload.ctrl);
                assert!(payload.alt);
                assert!(!payload.shift);
                assert!(!payload.meta);
            }
            other => panic!("expected shortcut rebound action, got {other:?}"),
        }
    }

    #[test]
    fn preferences_shortcut_search_accepts_text_after_click() {
        let mut dialog = PreferencesDialog::with_model_and_tab(
            AppUiPreferencesModel::default(),
            PreferencesDialogTab::Shortcuts,
        );
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        let search_rect = Rect::new(
            dialog.shortcut_viewport.x,
            dialog.shortcut_viewport.y - SHORTCUT_SEARCH_HEIGHT - 14.0,
            dialog.shortcut_viewport.width,
            SHORTCUT_SEARCH_HEIGHT,
        );
        click(&mut dialog, &mut ctx, search_rect.center());
        assert!(dialog.shortcut_search.is_focused());
        assert!(dialog.accepts_text_input());
        assert_eq!(
            dialog.event(&UiEvent::TextInput("save".into()), &mut ctx),
            EventResult::Handled
        );

        assert_eq!(dialog.shortcut_search_query, "save");
        assert!(dialog.shortcut_layout_rows.iter().any(
            |row| matches!(&row.kind, ShortcutLayoutRowKind::Command { id } if id == "file.save_project")
        ));
    }

    #[test]
    fn preferences_shortcut_keycaps_share_right_edge() {
        let model = AppUiPreferencesModel {
            shortcut_rows: vec![
                ShortcutPreferenceRow {
                    id: "test.one".into(),
                    command_title: "One".into(),
                    category: AppUiCommandCategory::File,
                    binding_label: "S".into(),
                    default_binding_label: "S".into(),
                    disabled: false,
                    overridden: false,
                    conflict_owner: None,
                    search_text: "one s".into(),
                },
                ShortcutPreferenceRow {
                    id: "test.two".into(),
                    command_title: "Two".into(),
                    category: AppUiCommandCategory::File,
                    binding_label: "Ctrl+S".into(),
                    default_binding_label: "Ctrl+S".into(),
                    disabled: false,
                    overridden: false,
                    conflict_owner: None,
                    search_text: "two ctrl s".into(),
                },
                ShortcutPreferenceRow {
                    id: "test.three".into(),
                    command_title: "Three".into(),
                    category: AppUiCommandCategory::File,
                    binding_label: "Ctrl+Shift+S".into(),
                    default_binding_label: "Ctrl+Shift+S".into(),
                    disabled: false,
                    overridden: false,
                    conflict_owner: None,
                    search_text: "three ctrl shift s".into(),
                },
            ],
            ..AppUiPreferencesModel::default()
        };
        let mut dialog =
            PreferencesDialog::with_model_and_tab(model, PreferencesDialogTab::Shortcuts);
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));

        let one = shortcut_keycap_rect(&dialog, "test.one");
        let two = shortcut_keycap_rect(&dialog, "test.two");
        let three = shortcut_keycap_rect(&dialog, "test.three");
        let right_one = one.x + one.width;
        let right_two = two.x + two.width;
        let right_three = three.x + three.width;

        assert_eq!(
            three.width,
            keycap_part_width("Ctrl")
                + keycap_part_width("Shift")
                + keycap_part_width("S")
                + 2.0 * SHORTCUT_KEYCAP_SEPARATOR
        );
        assert!((right_one - right_two).abs() < 0.001);
        assert!((right_two - right_three).abs() < 0.001);
        let viewport = dialog.shortcut_viewport;
        assert_eq!(
            viewport.x + viewport.width - right_three,
            SHORTCUT_SCROLLBAR_GAP + SHORTCUT_KEYCAP_ACTION_GAP
        );
        let action = PreferencesDialog::row_action_rect(three);
        assert!(action.x + action.width < three.x);
    }

    #[test]
    fn shortcut_rows_support_touch_toggle_and_context_menu_without_hover() {
        let mut dialog = PreferencesDialog::with_model_and_tab(
            AppUiPreferencesModel::default(),
            PreferencesDialogTab::Shortcuts,
        );
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let actions = RefCell::new(Vec::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );
        let position = command_row_rect(&dialog, "file.save_project").center();
        assert_eq!(
            dialog.touch_drag(position),
            mondrian_ui_core::widget::TouchDrag::Scroll
        );
        click(&mut dialog, &mut ctx, position);
        assert!(dialog.shortcut_capture.is_some());
        click(&mut dialog, &mut ctx, position);
        assert!(dialog.shortcut_capture.is_none());
        for event in [
            UiEvent::MouseDown {
                position,
                button: MouseButton::Right,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position,
                button: MouseButton::Right,
                modifiers: Modifiers::none(),
            },
        ] {
            dialog.event(&event, &mut ctx);
        }
        assert_eq!(
            dialog.shortcut_actions_menu.as_ref().map(|m| m.id.as_str()),
            Some("file.save_project")
        );
        assert!(dialog.shortcut_capture.is_none());
        assert!(actions.borrow().is_empty());
        let en = Localizer::new(AppUiLocale::EnUs).expect("English");
        let row = dialog.find_shortcut_row("file.import_media").expect("import");
        assert_eq!(localized_shortcut_title(Some(&en), row), "Import media");
    }

    #[test]
    fn preferences_shortcut_search_reveals_collapsed_category_commands_before_dispatch() {
        let mut dialog = PreferencesDialog::with_model_and_tab(
            AppUiPreferencesModel::default(),
            PreferencesDialogTab::Shortcuts,
        );
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let actions = RefCell::new(Vec::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        assert!(
            !dialog.shortcut_layout_rows.iter().any(
                |row| matches!(&row.kind, ShortcutLayoutRowKind::Command { id } if id == "panel.export")
            ),
            "Window category starts collapsed"
        );

        dialog.shortcut_search.set_text("export".to_owned());
        dialog.shortcut_search_query = "export".to_owned();
        dialog.rebuild_shortcut_layout_rows();
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));

        let export_action = shortcut_action_center(&dialog, "panel.export");
        assert!(dialog.shortcut_viewport.contains(export_action));
        hover(&mut dialog, &mut ctx, export_action);
        click(&mut dialog, &mut ctx, export_action);
        let disable_point = shortcut_action_menu_item_point(&dialog, "panel.export", 1);
        click(&mut dialog, &mut ctx, disable_point);

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 1);
        match &recorded[0] {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_PREFERENCES_SHORTCUT_DISABLED);
                let payload: PreferencesShortcutPayload =
                    serde_json::from_value(payload.clone()).unwrap();
                assert_eq!(payload.id, "panel.export");
            }
            other => panic!("expected shortcut disabled action, got {other:?}"),
        }
    }

    #[test]
    fn preferences_model_reads_real_app_state_values() {
        let mut state = AppState::new();
        state.test_set_project_path("E:/projects/edit.mdp".into());
        state.test_set_sequence(Some(mondrian_timeline::sequence::Sequence::new("Cut")));
        state.test_project_settings_mut().proxy_enabled = true;
        state.export_draft.range = TimelineExportRange::EntireSequence;
        state.export_draft.output_path = "E:/renders/cut.mp4".to_owned();

        let model = AppUiPreferencesModel::from_app_state(
            &state,
            WorkspacePreset::Color,
            ThemePreference::Light,
            ThemePreset::Light,
        );

        assert_eq!(
            model.workspace,
            WorkspaceLabel::Preset(WorkspacePreset::Color)
        );
        assert_eq!(model.theme_preference, ThemePreference::Light);
        assert_eq!(model.resolved_theme_preset, ThemePreset::Light);
        assert_eq!(model.theme_label, ThemePreference::Light.display_name());
        assert!(model.project_status.contains("edit.mdp"));
        assert!(model.sequence_summary.contains("Cut"));
        assert_eq!(model.proxy_mode, "已启用");
        assert_eq!(model.export_range, "整个序列");
        assert_eq!(model.export_output, "E:/renders/cut.mp4");
    }

    #[test]
    fn display_preferences_expose_engine_qualified_targets_and_structured_diagnostics() {
        let state = AppState::new();
        let mut model = AppUiPreferencesModel::from_app_state(
            &state,
            WorkspacePreset::Editing,
            ThemePreference::System,
            ThemePreset::Dark,
        );
        assert!(model
            .monitor_output_choices
            .iter()
            .any(|choice| { matches!(choice.intent, MonitorOutputIntent::MatchProgramOutput) }));
        assert!(model.monitor_output_choices.iter().any(|choice| {
            matches!(
                choice.intent,
                MonitorOutputIntent::OcioDisplayView { ref display, ref view }
                    if display == "Display P3 - Display" && view == "Mondrian Standard SDR v2"
            )
        }));

        let snapshot = mondrian_core::display_probe::FakeDisplayProbe::sdr_pass().snapshot;
        model.set_display_output_snapshot(Some(snapshot.clone()));
        let mut dialog =
            PreferencesDialog::with_model_and_tab(model, PreferencesDialogTab::Display);
        dialog.layout(Rect::new(0.0, 0.0, 1024.0, 720.0));

        assert_eq!(dialog.model().display_output_snapshot, Some(snapshot));
        assert!(!dialog.content_labels.iter().any(|label| label.text().contains("Surface")));
        let diagnostics = content_rows_for_tab(PreferencesDialogTab::Developer, dialog.model());
        assert!(diagnostics.iter().any(|row| row.text.contains("Surface")));
        dialog.set_active_tab(PreferencesDialogTab::Developer);
        assert!(dialog.diagnostics.child(0).is_some());
    }

    #[test]
    fn preferences_model_reports_effective_project_proxy_policy() {
        let mut state = AppState::new();
        state.auto_proxy_enabled = true;
        state.test_project_settings_mut().proxy_enabled = false;

        let model = AppUiPreferencesModel::from_app_state(
            &state,
            WorkspacePreset::Editing,
            ThemePreference::System,
            ThemePreset::Dark,
        );

        assert_eq!(model.proxy_mode, "已禁用");
    }

    #[test]
    fn audio_device_model_preserves_specific_identity_and_marks_current_row() {
        let device_id = mondrian_media::RealtimeAudioOutputDeviceId::new("wasapi:studio-out")
            .expect("fixture identity");
        let selection =
            RealtimeAudioOutputDeviceSelection::Specific { device_id: device_id.clone() };
        let model = AppUiPreferencesModel::from_app_state_with_shortcut_overrides_and_audio_output(
            &AppState::new(),
            WorkspacePreset::Editing,
            ThemePreference::System,
            ThemePreset::Dark,
            &[],
            WaveformDisplay::BottomAligned,
            ViewerCanvasBackground::Checkerboard,
            selection.clone(),
            AudioOutputDeviceCatalogState::Ready(RealtimeAudioOutputDeviceCatalog {
                host_name: "WASAPI".to_owned(),
                devices: vec![mondrian_media::RealtimeAudioOutputDeviceDescriptor {
                    device_id: Some(device_id),
                    display_name: "Studio Output".to_owned(),
                    is_system_default: false,
                    device_id_error: None,
                    description_error: None,
                }],
            }),
        );

        assert_eq!(model.audio_output_device_label, "Studio Output · 共享");
        let items = audio_output_device_items(&model);
        let selected = items
            .iter()
            .find(|item| item.checked == Some(true))
            .expect("checked device row");
        let action = selected.action().expect("device selection action");
        let Action::Custom { name, payload, .. } = action else {
            panic!("expected custom device selection action");
        };
        assert_eq!(name, APP_SHELL_PREFERENCES_AUDIO_OUTPUT_DEVICE_CHANGED);
        assert_eq!(
            serde_json::from_value::<PreferencesAudioOutputDevicePayload>(payload.clone())
                .expect("device payload")
                .selection,
            selection
        );
    }

    #[test]
    fn preferences_theme_button_dispatches_theme_action() {
        let mut dialog = PreferencesDialog::new();
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let actions = RefCell::new(Vec::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );
        let light_center = dialog.theme_group.segment_rect(2).center();

        dialog.event(
            &UiEvent::MouseDown {
                position: light_center,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        dialog.event(
            &UiEvent::MouseUp {
                position: light_center,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 1);
        match &recorded[0] {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_PREFERENCES_THEME_CHANGED);
                assert_eq!(
                    serde_json::from_value::<crate::app::ui_actions::PreferencesThemePayload>(
                        payload.clone()
                    )
                    .unwrap()
                    .preference,
                    ThemePreference::Light
                );
            }
            other => panic!("expected preferences theme action, got {other:?}"),
        }
    }

    #[test]
    fn preferences_nav_dispatches_tab_action() {
        let mut dialog = PreferencesDialog::new();
        dialog.layout(Rect::new(0.0, 0.0, 1000.0, 700.0));
        let actions = RefCell::new(Vec::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );
        let media_button = dialog.nav_buttons.get(1).expect("media nav button should exist").id();
        let content = dialog.surface.content_rect(dialog.card);
        let body_top = content.y;
        let nav_x = dialog.card.x + SIDEBAR_PADDING;
        let media_bounds = Rect::new(
            nav_x,
            body_top + NAV_BUTTON_HEIGHT + NAV_BUTTON_GAP,
            NAV_WIDTH,
            NAV_BUTTON_HEIGHT,
        );

        assert_ne!(media_button, WidgetId::new());
        dialog.event(
            &UiEvent::MouseDown {
                position: media_bounds.center(),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        dialog.event(
            &UiEvent::MouseUp {
                position: media_bounds.center(),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 1);
        match &recorded[0] {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_PREFERENCES_TAB_CHANGED);
                assert_eq!(
                    serde_json::from_value::<PreferencesTabPayload>(payload.clone()).unwrap(),
                    PreferencesTabPayload::Media
                );
            }
            other => panic!("expected preferences tab action, got {other:?}"),
        }
    }

    #[test]
    fn preferences_escape_closes_modal() {
        let mut dialog = PreferencesDialog::new();
        let actions = RefCell::new(Vec::new());
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        assert_eq!(
            dialog.event(
                &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );
        let action = actions.borrow()[0].clone();
        match &action {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_CLOSE_MODAL);
                assert!(payload.is_null());
            }
            other => panic!("expected close modal action, got {other:?}"),
        }
    }
}
