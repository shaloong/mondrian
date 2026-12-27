//! Project proxy and color settings.
//!
//! The dialog keeps a local draft. A single Authoring Session edit commits the
//! policy and validated color environment while preserving per-Sequence settings.

use fluent_bundle::FluentArgs;
use mondrian_core::display_labels::color_space_label;
use mondrian_core::{ColorEngine, ColorSpace, WorkingColorSpace};
use mondrian_platform::PlatformService;
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, Widget};
use mondrian_ui_widgets::label::LabelColor;
use mondrian_ui_widgets::menu::Dropdown;
use mondrian_ui_widgets::{Button, Checkbox, DialogSurface, Label};

use crate::app::ui_actions::{
    app_shell_close_modal_action, app_shell_confirm_project_settings_action,
    app_shell_project_settings_draft_changed_action, ProjectSettingsDraftUpdatePayload,
};
use crate::app_ui::color_management_controls::{
    choose_custom_ocio_config_with_locale, color_engine_label_in_locale,
    color_engine_menu_items_in_locale,
};
use crate::app_ui::localization::{AppUiLocale, Localizer};

/// Project preferences edited as a single transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUiProjectSettingsDraft {
    /// Proposed complete project color engine.
    pub engine: ColorEngine,
    /// Whether proxy generation and preview are enabled for this project.
    pub proxy_enabled: bool,
    /// Distinct Sequence working/output pairs required by the future-Sequence
    /// template and every current Sequence.
    sequence_color_contracts: Vec<(WorkingColorSpace, ColorSpace)>,
}

impl AppUiProjectSettingsDraft {
    /// Build a draft from the complete current Project color requirements.
    pub fn new(
        engine: ColorEngine,
        sequence_color_contracts: Vec<(WorkingColorSpace, ColorSpace)>,
    ) -> Self {
        Self {
            engine,
            sequence_color_contracts,
            proxy_enabled: false,
        }
    }
    /// Initialize the draft with the saved proxy policy.
    pub fn with_proxy_enabled(mut self, enabled: bool) -> Self {
        self.proxy_enabled = enabled;
        self
    }

    /// Apply one shell-local update.
    pub fn apply_update(&mut self, update: ProjectSettingsDraftUpdatePayload) {
        match update {
            ProjectSettingsDraftUpdatePayload::ColorEngine(engine) => self.engine = engine,
            ProjectSettingsDraftUpdatePayload::ProxyEnabled(enabled) => {
                self.proxy_enabled = enabled
            }
        }
    }

    fn working_space_summary(&self, locale: AppUiLocale) -> String {
        let mut working_spaces = Vec::new();
        for (working_space, _) in &self.sequence_color_contracts {
            if !working_spaces.contains(working_space) {
                working_spaces.push(*working_space);
            }
        }
        working_spaces.into_iter().map(working_space_label).collect::<Vec<_>>().join(
            if locale == AppUiLocale::EnUs {
                ", "
            } else {
                "、"
            },
        )
    }
}

fn project_color_dropdown_for(
    draft: &AppUiProjectSettingsDraft,
    localizer: Option<&Localizer>,
) -> Dropdown {
    Dropdown::new(
        color_engine_label_in_locale(&draft.engine, localizer),
        color_engine_menu_items_in_locale(
            |engine| {
                app_shell_project_settings_draft_changed_action(
                    ProjectSettingsDraftUpdatePayload::ColorEngine(engine),
                )
            },
            localizer,
        ),
    )
    .with_max_visible_items(4)
}

fn working_space_label(working_space: WorkingColorSpace) -> &'static str {
    match working_space {
        WorkingColorSpace::LinearRec709 => "Linear Rec. 709",
        WorkingColorSpace::LinearRec2020 => "Linear Rec. 2020",
        WorkingColorSpace::LinearP3D65 => "Linear P3-D65",
        WorkingColorSpace::AcesCg => "ACEScg",
    }
}

fn engine_detail(
    engine: &ColorEngine,
    working_space_summary: &str,
    localizer: Option<&Localizer>,
) -> String {
    match engine {
        ColorEngine::MondrianStandard { .. } => {
            let fallback = format!("当前工作空间  {working_space_summary}");
            let mut args = FluentArgs::new();
            args.set("workingSpaces", working_space_summary);
            localizer.map_or(fallback, |localizer| {
                localizer.format("project-settings-builtin-detail", Some(&args))
            })
        }
        ColorEngine::Aces { preset } => {
            let fallback = format!(
                "正式 OCIO 内置配置：{} · 当前工作空间：{}",
                preset.builtin_name(),
                working_space_summary
            );
            let mut args = FluentArgs::new();
            args.set("preset", preset.builtin_name());
            args.set("workingSpaces", working_space_summary);
            localizer.map_or(fallback, |localizer| {
                localizer.format("project-settings-aces-detail", Some(&args))
            })
        }
        ColorEngine::CustomOcio { identity } => {
            let outputs = identity
                .outputs()
                .iter()
                .map(|output| {
                    format!(
                        "{}: {} / {}",
                        color_space_label(output.output_color_space()),
                        output.display(),
                        output.view()
                    )
                })
                .collect::<Vec<_>>()
                .join(
                    if localizer.is_some_and(|localizer| localizer.locale() == AppUiLocale::EnUs) {
                        "; "
                    } else {
                        "；"
                    },
                );
            let fallback = format!(
                "{}\n输出绑定：{}\n配置 SHA-256：{}",
                identity.source(),
                outputs,
                identity.config_sha256()
            );
            let mut args = FluentArgs::new();
            args.set("source", identity.source().to_string());
            args.set("outputs", outputs);
            args.set("sha256", identity.config_sha256());
            localizer.map_or(fallback, |localizer| {
                localizer.format("project-settings-custom-detail", Some(&args))
            })
        }
    }
}

const CARD_MIN_WIDTH: f32 = 360.0;
const CARD_HEIGHT: f32 = 270.0;
const CUSTOM_HEIGHT: f32 = 354.0;
const ERROR_HEIGHT: f32 = 44.0;
const CONTENT_PADDING: f32 = 20.0;
const TITLE_FONT_SIZE: f32 = 18.0;
const LABEL_FONT_SIZE: f32 = 12.0;
const TITLE_Y: f32 = 0.0;
const PROXY_Y: f32 = 38.0;
const MODE_LABEL_Y: f32 = 80.0;
const MODE_DROPDOWN_Y: f32 = 102.0;
const DROPDOWN_HEIGHT: f32 = 32.0;
const DETAIL_Y: f32 = 148.0;
const BUTTON_WIDTH: f32 = 88.0;
const BUTTON_HEIGHT: f32 = 32.0;
const BUTTON_GAP: f32 = 8.0;
const BUTTON_BOTTOM_INSET: f32 = 20.0;

/// App UI project-level color-management dialog.
pub struct ProjectSettingsDialog {
    id: WidgetId,
    draft: AppUiProjectSettingsDraft,
    localizer: Option<Localizer>,
    bounds: Rect,
    card: Rect,
    title_label: Label,
    proxy: Checkbox,
    mode_label: Label,
    mode_dropdown: Dropdown,
    detail_label: Label,
    error_label: Label,
    cancel_button: Button,
    apply_button: Button,
}

impl ProjectSettingsDialog {
    /// Build a project-settings dialog from current state.
    pub fn new(draft: AppUiProjectSettingsDraft) -> Self {
        Self::with_locale(draft, AppUiLocale::ZhCn)
    }

    /// Build a project-settings dialog in the selected machine-local language.
    pub fn with_locale(draft: AppUiProjectSettingsDraft, locale: AppUiLocale) -> Self {
        let localizer = Localizer::new(locale).ok();
        let text = |id: &str, fallback: &str| {
            localizer
                .as_ref()
                .map_or_else(|| fallback.to_owned(), |localizer| localizer.text(id))
        };
        let mode_dropdown = project_color_dropdown_for(&draft, localizer.as_ref());
        let detail_label = Label::new(engine_detail(
            &draft.engine,
            &draft.working_space_summary(locale),
            localizer.as_ref(),
        ))
        .secondary()
        .with_font_size(LABEL_FONT_SIZE)
        .with_padding(0.0, 0.0)
        .wrapped();
        let title = text("project-settings-title", "项目色彩引擎");
        let heading = text("project-settings-heading", "项目设置");
        let proxy = Checkbox::new(
            text("project-settings-proxy", "启用代理并在导入视频时自动生成"),
            draft.proxy_enabled,
        )
        .on_change(|enabled| {
            app_shell_project_settings_draft_changed_action(
                ProjectSettingsDraftUpdatePayload::ProxyEnabled(enabled),
            )
        });
        let cancel = text("project-settings-cancel", "取消");
        let apply = text("project-settings-apply", "应用");
        Self {
            id: WidgetId::new(),
            draft,
            localizer,
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title_label: Label::new(heading)
                .popover_foreground()
                .with_font_size(TITLE_FONT_SIZE)
                .with_padding(0.0, 0.0),
            proxy,
            mode_label: Label::new(title)
                .muted()
                .with_font_size(LABEL_FONT_SIZE)
                .with_padding(0.0, 0.0),
            mode_dropdown,
            detail_label,
            error_label: Label::new("")
                .with_semantic_color(LabelColor::Destructive)
                .with_font_size(LABEL_FONT_SIZE)
                .with_padding(0.0, 0.0)
                .wrapped(),
            cancel_button: Button::new(cancel).secondary().on_click(app_shell_close_modal_action()),
            apply_button: Button::new(apply)
                .primary()
                .on_click(app_shell_confirm_project_settings_action()),
        }
    }

    /// Apply one draft update and rebuild derived controls.
    pub fn apply_update(&mut self, update: ProjectSettingsDraftUpdatePayload) {
        self.draft.apply_update(update);
        self.proxy.set_checked(self.draft.proxy_enabled);
        self.mode_dropdown = project_color_dropdown_for(&self.draft, self.localizer.as_ref());
        self.detail_label.set_text(engine_detail(
            &self.draft.engine,
            &self.draft.working_space_summary(
                self.localizer.as_ref().map(Localizer::locale).unwrap_or(AppUiLocale::ZhCn),
            ),
            self.localizer.as_ref(),
        ));
        self.error_label.set_text(String::new());
        if self.bounds.width > 0.0 && self.bounds.height > 0.0 {
            self.layout(self.bounds);
        }
    }

    /// Run native Custom OCIO selection and update only after complete pinning.
    pub fn choose_custom_ocio(&mut self, platform: &dyn PlatformService) {
        match choose_custom_ocio_config_with_locale(
            platform,
            &self.draft.sequence_color_contracts,
            self.localizer.as_ref(),
        ) {
            Ok(Some(engine)) => {
                self.apply_update(ProjectSettingsDraftUpdatePayload::ColorEngine(engine));
            }
            Ok(None) => {}
            Err(error) => {
                self.error_label.set_text(error);
                self.layout(self.bounds);
            }
        }
    }

    fn surface(&self) -> DialogSurface {
        let (width, mut height) = match &self.draft.engine {
            ColorEngine::MondrianStandard { .. } => (460.0, CARD_HEIGHT),
            ColorEngine::Aces { .. } => (520.0, CARD_HEIGHT + 22.0),
            ColorEngine::CustomOcio { .. } => (560.0, CUSTOM_HEIGHT),
        };
        if !self.error_label.text().is_empty() {
            height += ERROR_HEIGHT;
        }
        DialogSurface::new(
            Size::new(CARD_MIN_WIDTH, CARD_HEIGHT),
            Size::new(width, height),
        )
        .with_content_padding(CONTENT_PADDING)
    }

    /// Read the current draft.
    pub fn draft(&self) -> &AppUiProjectSettingsDraft {
        &self.draft
    }

    #[cfg(test)]
    pub fn error_text(&self) -> &str {
        self.error_label.text()
    }
}

impl Widget for ProjectSettingsDialog {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, _constraint: LayoutConstraint) -> Size {
        self.surface().preferred_size()
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        let surface = self.surface();
        self.card = surface.card_rect(bounds);
        let content = surface.content_rect(self.card);
        self.title_label.layout(Rect::new(
            content.x,
            content.y + TITLE_Y,
            content.width,
            26.0,
        ));
        self.proxy.layout(Rect::new(
            content.x,
            content.y + PROXY_Y,
            content.width,
            DROPDOWN_HEIGHT,
        ));
        self.mode_label.layout(Rect::new(
            content.x,
            content.y + MODE_LABEL_Y,
            content.width,
            18.0,
        ));
        self.mode_dropdown.layout(Rect::new(
            content.x,
            content.y + MODE_DROPDOWN_Y,
            content.width,
            DROPDOWN_HEIGHT,
        ));
        let button_y = self.card.y + self.card.height - BUTTON_BOTTOM_INSET - BUTTON_HEIGHT;
        let detail_y = content.y + DETAIL_Y;
        let error_height = if self.error_label.text().is_empty() {
            0.0
        } else {
            ERROR_HEIGHT
        };
        let error_y = (button_y - 16.0 - error_height).max(detail_y);
        self.detail_label.layout(Rect::new(
            content.x,
            detail_y,
            content.width,
            (error_y - detail_y - 4.0).max(0.0),
        ));
        self.error_label.layout(Rect::new(
            content.x,
            error_y,
            content.width,
            (button_y - 16.0 - error_y).max(0.0),
        ));
        self.cancel_button.layout(Rect::new(
            self.card.x + self.card.width - CONTENT_PADDING - BUTTON_WIDTH * 2.0 - BUTTON_GAP,
            button_y,
            BUTTON_WIDTH,
            BUTTON_HEIGHT,
        ));
        self.apply_button.layout(Rect::new(
            self.card.x + self.card.width - CONTENT_PADDING - BUTTON_WIDTH,
            button_y,
            BUTTON_WIDTH,
            BUTTON_HEIGHT,
        ));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        match event {
            UiEvent::KeyDown { key: KeyCode::Escape, .. } => {
                (ctx.dispatch)(app_shell_close_modal_action());
                return EventResult::Handled;
            }
            UiEvent::KeyDown { key: KeyCode::Enter, .. } => {
                (ctx.dispatch)(app_shell_confirm_project_settings_action());
                return EventResult::Handled;
            }
            UiEvent::MouseDown { position, .. }
                if self.surface().is_outside_card(self.card, *position) =>
            {
                return EventResult::Handled;
            }
            _ => {}
        }
        if self.mode_dropdown.event(event, ctx) == EventResult::Handled
            || self.proxy.event(event, ctx) == EventResult::Handled
            || self.apply_button.event(event, ctx) == EventResult::Handled
            || self.cancel_button.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        let surface = self.surface();
        surface.paint(self.bounds, self.card, ctx);
        surface.paint_action_divider(
            self.card,
            self.card.y + self.card.height - BUTTON_BOTTOM_INSET - BUTTON_HEIGHT,
            ctx,
        );
        self.title_label.paint(ctx);
        self.proxy.paint(ctx);
        self.mode_label.paint(ctx);
        self.mode_dropdown.paint(ctx);
        self.detail_label.paint(ctx);
        self.error_label.paint(ctx);
        self.cancel_button.paint(ctx);
        self.apply_button.paint(ctx);
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        8
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.title_label),
            1 => Some(&self.proxy),
            2 => Some(&self.mode_label),
            3 => Some(&self.mode_dropdown),
            4 => Some(&self.detail_label),
            5 => Some(&self.error_label),
            6 => Some(&self.cancel_button),
            7 => Some(&self.apply_button),
            _ => None,
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.title_label),
            1 => Some(&mut self.proxy),
            2 => Some(&mut self.mode_label),
            3 => Some(&mut self.mode_dropdown),
            4 => Some(&mut self.detail_label),
            5 => Some(&mut self.error_label),
            6 => Some(&mut self.cancel_button),
            7 => Some(&mut self.apply_button),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{AcesConfigPreset, OcioConfigSource, ProjectColorEnvironment};
    use std::path::PathBuf;

    #[test]
    fn english_project_color_dialog_reprojects_details_without_changing_draft() {
        let draft = AppUiProjectSettingsDraft::new(
            ColorEngine::mondrian_standard(),
            vec![(WorkingColorSpace::LinearRec709, ColorSpace::Rec709)],
        );
        let mut dialog = ProjectSettingsDialog::with_locale(draft, AppUiLocale::EnUs);
        assert_eq!(dialog.title_label.text(), "Project Settings");
        assert_eq!(dialog.mode_label.text(), "Project color engine");
        assert!(!dialog.proxy.is_checked());
        dialog.apply_update(ProjectSettingsDraftUpdatePayload::ProxyEnabled(true));
        assert!(dialog.proxy.is_checked());
        assert!(dialog.detail_label.text().contains("Linear Rec. 709"));
        assert!(!dialog.detail_label.text().contains("mondrian_standard"));
        dialog.layout(Rect::new(0.0, 0.0, 960.0, 540.0));
        assert_eq!(dialog.card.height, CARD_HEIGHT);
        dialog.error_label.set_text("Unreadable configuration".to_owned());
        dialog.layout(dialog.bounds);
        assert_eq!(dialog.card.height, CARD_HEIGHT + ERROR_HEIGHT);
        assert!(dialog
            .mode_dropdown
            .items()
            .iter()
            .any(|item| item.label == "Choose custom OpenColorIO…"));

        let aces = ColorEngine::Aces { preset: AcesConfigPreset::StudioV4Aces2Ocio25 };
        dialog.apply_update(ProjectSettingsDraftUpdatePayload::ColorEngine(aces.clone()));
        assert_eq!(dialog.draft().engine, aces);
        assert_eq!(dialog.mode_dropdown.label(), "ACES 2.0 Studio");
        assert!(dialog.detail_label.text().contains("Built-in OCIO configuration:"));
        assert!(dialog.detail_label.text().contains("Linear Rec. 709"));
    }

    #[test]
    fn custom_ocio_identity_details_keep_their_exact_evidence_in_english() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../mondrian-core/assets/ocio/mondrian_default_ocio_v2.ocio");
        let contracts = vec![(WorkingColorSpace::LinearRec709, ColorSpace::Rec709)];
        let engine =
            ProjectColorEnvironment::custom_ocio(OcioConfigSource::Path { path }, &contracts)
                .expect("valid bundled OCIO config")
                .into_engine();
        let identity = engine.custom_ocio_identity().expect("custom identity");
        let expected_sha = identity.config_sha256().to_string();
        let dialog = ProjectSettingsDialog::with_locale(
            AppUiProjectSettingsDraft::new(engine, contracts),
            AppUiLocale::EnUs,
        );

        assert_eq!(dialog.mode_dropdown.label(), "Custom OpenColorIO");
        assert!(dialog.detail_label.text().contains("Output bindings:"));
        assert!(dialog.detail_label.text().contains("Configuration SHA-256:"));
        assert!(dialog.detail_label.text().contains(&expected_sha));
    }
}
