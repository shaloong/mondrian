//! Product preference composition for the machine-local timeline cache.
//! The versioned store owns maintenance; this view only presents its facts and
//! lowers user actions to the existing host.
use crate::app::preview_cache_policy::{
    PreviewCachePolicy, PreviewCachePolicyChange, GIB, MAX_GIB,
};
use crate::app::preview_render_cache::{PreviewCacheClearState, PreviewCacheRuntimeStatus};
use crate::app::ui_actions::{
    app_shell_preview_cache_preferences_action as action, PreviewCachePreferencesAction,
};
use crate::app_ui::localization::{AppUiLocale, Localizer};
use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
use mondrian_ui_core::{Widget, WidgetId};
use mondrian_ui_layout::AlignItems;
use mondrian_ui_theme::current_theme;
use mondrian_ui_widgets::{
    Button, FlexChild, FlexContainer, Label, NumberInput, PropertyPanel, PropertyPanelOptions,
    PropertyRow, PropertySection, ScrollView, TextInput,
};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CachePreferencesModel {
    /// None until the user first opens the Cache page.
    pub(crate) saved: Option<Result<PreviewCachePolicy, String>>,
    pub(crate) runtime: PreviewCacheRuntimeStatus,
    pub(crate) error: Option<String>,
}

struct PaneControls {
    directory: WidgetId,
    capacity: WidgetId,
    reserve: WidgetId,
    policy: WidgetId,
    summary: WidgetId,
    clear_button: WidgetId,
}

pub(super) struct CachePreferencesPane {
    pub(super) panel: ScrollView,
    model: CachePreferencesModel,
    locale: AppUiLocale,
    status: PaneControls,
}

fn status_label() -> Label {
    Label::new("")
        .muted()
        .wrapped()
        .with_font_size(current_theme().typography.button.font_size)
        .with_padding(0.0, 0.0)
}

fn full_row(widget: impl Widget + 'static) -> PropertyRow {
    PropertyRow::new("", Box::new(widget))
        .with_label_width(0.0)
        .with_content_height()
}

impl CachePreferencesPane {
    pub(super) fn new(model: CachePreferencesModel, locale: AppUiLocale) -> Self {
        let localizer = Localizer::new(locale).expect("bundled UI locale");
        let raw = model.saved.as_ref().and_then(|saved| saved.as_ref().ok());
        let enabled = raw.is_some();
        let policy = raw.cloned().unwrap_or_default();
        let directory = TextInput::new(localizer.text("preferences-cache-default-directory"))
            .with_text(
                policy
                    .directory
                    .as_ref()
                    .map_or_else(String::new, |path| path.display().to_string()),
            )
            .enabled(enabled)
            .on_commit(|text| {
                action(PreviewCachePreferencesAction::Change(
                    PreviewCachePolicyChange::Directory(
                        (!text.is_empty()).then(|| PathBuf::from(text)),
                    ),
                ))
            });
        let browse = Button::new(localizer.text("preferences-cache-browse"))
            .secondary()
            .enabled(enabled)
            .on_click(action(PreviewCachePreferencesAction::BrowseDirectory));
        let directory_id = directory.id();
        let directory_row = FlexContainer::row(vec![
            FlexChild::flex(Box::new(directory), 1.0),
            FlexChild::fixed(Box::new(browse)),
        ])
        .with_gap(current_theme().spacing.sm)
        .with_align_items(AlignItems::Center);
        let mut capacity = NumberInput::new(policy.capacity_gib as i64, 1, MAX_GIB as i64)
            .with_decimals(0)
            .with_step(1)
            .with_height(current_theme().spacing.inspector_field_height)
            .with_affixes("", "GiB")
            .enabled(enabled)
            .on_change(|value| {
                action(PreviewCachePreferencesAction::Change(
                    PreviewCachePolicyChange::CapacityGiB(value as u64),
                ))
            });
        capacity.set_accessible_name(Some(localizer.text("preferences-cache-capacity")));
        let mut reserve = NumberInput::new(policy.reserve_gib as i64, 0, MAX_GIB as i64)
            .with_decimals(0)
            .with_step(1)
            .with_height(current_theme().spacing.inspector_field_height)
            .with_affixes("", "GiB")
            .enabled(enabled)
            .on_change(|value| {
                action(PreviewCachePreferencesAction::Change(
                    PreviewCachePolicyChange::ReserveGiB(value as u64),
                ))
            });
        reserve.set_accessible_name(Some(localizer.text("preferences-cache-reserve")));
        let reset =
            Button::new(localizer.text("preferences-cache-reset"))
                .minimal()
                .on_click(action(PreviewCachePreferencesAction::Change(
                    PreviewCachePolicyChange::Reset,
                )));
        let policy_label = status_label();
        let summary = status_label();
        let clear = Button::new(localizer.text("preferences-cache-clear"))
            .secondary()
            .on_click(action(PreviewCachePreferencesAction::Clear));
        let status = PaneControls {
            directory: directory_id,
            capacity: capacity.id(),
            reserve: reserve.id(),
            policy: policy_label.id(),
            summary: summary.id(),
            clear_button: clear.id(),
        };
        let spacing = &current_theme().spacing;
        let actions = |label: Label, button: Button| {
            full_row(
                FlexContainer::row(vec![
                    FlexChild::flex(Box::new(label), 1.0),
                    FlexChild::fixed(Box::new(button)),
                ])
                .with_gap(spacing.md)
                .with_align_items(AlignItems::Center)
                .stack_below(340.0),
            )
        };
        let saved = PropertySection::new("")
            .with_row(PropertyRow::new(
                localizer.text("preferences-cache-directory"),
                Box::new(directory_row),
            ))
            .with_row(
                PropertyRow::new(
                    localizer.text("preferences-cache-capacity"),
                    Box::new(capacity),
                )
                .with_height(current_theme().spacing.inspector_transform_row_height),
            )
            .with_row(
                PropertyRow::new(
                    localizer.text("preferences-cache-reserve"),
                    Box::new(reserve),
                )
                .with_height(current_theme().spacing.inspector_transform_row_height),
            )
            .with_row(actions(policy_label, reset));
        let active = PropertySection::new(localizer.text("preferences-cache-runtime"))
            .with_row(actions(summary, clear));
        let panel = PropertyPanel::with_options(
            localizer.text("preferences-tab-cache"),
            PropertyPanelOptions {
                margin: 0.0,
                label_width: spacing.property_row_height * 5.0,
                row_height: spacing.inspector_transform_row_height,
                ..PropertyPanelOptions::default()
            },
        )
        .with_embedded_panel_chrome()
        .on_dialog_surface()
        .with_row_gap(spacing.xs)
        .with_section(saved)
        .with_section(active);
        let panel = ScrollView::new(Some(Box::new(panel)));
        let mut pane = Self { panel, model, locale, status };
        pane.refresh_status(&localizer);
        pane
    }

    pub(super) fn accepts_text_input(&self) -> bool {
        fn accepts(widget: &dyn Widget) -> bool {
            widget.accepts_text_input()
                || (0..widget.child_count()).any(|index| widget.child(index).is_some_and(accepts))
        }
        accepts(&self.panel)
    }

    /// Background facts and accepted edits retain their controls. Rebuild
    /// only for a changed locale, input availability or conflicting local draft.
    pub(super) fn set_model(&mut self, model: CachePreferencesModel, locale: AppUiLocale) {
        let available =
            |model: &CachePreferencesModel| model.saved.as_ref().is_some_and(Result::is_ok);
        if self.locale != locale || available(&self.model) != available(&model) {
            *self = Self::new(model, locale);
            return;
        }
        if self.model == model {
            return;
        }
        let policy_changed = self.model.saved != model.saved;
        self.model = model;
        if policy_changed && !self.refresh_policy_fields() {
            *self = Self::new(self.model.clone(), locale);
            return;
        }
        let localizer = Localizer::new(locale).expect("bundled UI locale");
        self.refresh_status(&localizer);
    }

    fn refresh_policy_fields(&mut self) -> bool {
        let Some(Ok(policy)) = &self.model.saved else {
            return true;
        };
        let mut tree = WidgetTreeView::new(&mut self.panel);
        let directory = policy
            .directory
            .as_ref()
            .map_or_else(String::new, |path| path.display().to_string());
        let Some(input) = tree
            .get_mut(self.status.directory)
            .and_then(Widget::as_any_mut)
            .and_then(|any| any.downcast_mut::<TextInput>())
        else {
            return false;
        };
        if input.text() != directory {
            if input.is_focused() {
                return false;
            }
            input.set_text(directory);
        }
        for (id, value) in [
            (self.status.capacity, policy.capacity_gib),
            (self.status.reserve, policy.reserve_gib),
        ] {
            let Some(input) = tree
                .get_mut(id)
                .and_then(Widget::as_any_mut)
                .and_then(|any| any.downcast_mut::<NumberInput<i64>>())
            else {
                return false;
            };
            let value = value as i64;
            if input.committed_value() != value && !input.set_unfocused_value(value) {
                return false;
            }
        }
        true
    }

    fn refresh_status(&mut self, localizer: &Localizer) {
        let saved_config = self
            .model
            .saved
            .as_ref()
            .and_then(|saved| saved.as_ref().ok())
            .and_then(|policy| policy.resolved_config().ok());
        let runtime = &self.model.runtime;
        let pending = saved_config.is_some() && saved_config != runtime.active_config;
        let active = runtime.active_config.as_ref().map_or_else(
            || {
                runtime.start_failure.as_ref().map_or_else(
                    || localizer.text("preferences-cache-unavailable"),
                    |detail| localizer.format_text("preferences-cache-failed", "error", detail),
                )
            },
            |config| {
                if pending
                    || self
                        .model
                        .saved
                        .as_ref()
                        .and_then(|s| s.as_ref().ok())
                        .is_some_and(|s| s.directory.is_none())
                {
                    config.root.display().to_string()
                } else {
                    String::new()
                }
            },
        );
        let usage = if runtime.active_config.is_some() {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set(
                "size",
                format!(
                    "{:.2}",
                    runtime.diagnostics.resident_bytes as f64 / GIB as f64
                ),
            );
            args.set("entries", runtime.diagnostics.resident_entries.to_string());
            localizer.format("preferences-cache-usage", Some(&args))
        } else {
            String::new()
        };
        let maintenance = match &runtime.clear {
            PreviewCacheClearState::Idle => String::new(),
            PreviewCacheClearState::Pending => localizer.text("preferences-cache-clearing"),
            PreviewCacheClearState::Completed(removed) => {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("size", format!("{:.2}", removed.bytes as f64 / GIB as f64));
                args.set("entries", removed.entries.to_string());
                localizer.format("preferences-cache-cleared", Some(&args))
            }
            PreviewCacheClearState::Failed(detail) => {
                localizer.format_text("preferences-cache-failed", "error", detail)
            }
        };
        let error = self
            .model
            .error
            .as_ref()
            .or_else(|| self.model.saved.as_ref().and_then(|result| result.as_ref().err()))
            .map_or_else(String::new, |detail| {
                localizer.format_text("preferences-cache-failed", "error", detail)
            });
        let policy = if !error.is_empty() {
            error
        } else if pending {
            localizer.text("preferences-cache-policy-next-start")
        } else {
            String::new()
        };
        let summary = [usage, active, maintenance]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let mut tree = WidgetTreeView::new(&mut self.panel);
        for (id, value) in [(self.status.policy, policy), (self.status.summary, summary)] {
            if let Some(label) = tree
                .get_mut(id)
                .and_then(Widget::as_any_mut)
                .and_then(|any| any.downcast_mut::<Label>())
            {
                label.set_text(value);
            }
        }
        if let Some(clear) = tree
            .get_mut(self.status.clear_button)
            .and_then(Widget::as_any_mut)
            .and_then(|any| any.downcast_mut::<Button>())
        {
            clear.set_enabled(
                runtime.active_config.is_some()
                    && !matches!(runtime.clear, PreviewCacheClearState::Pending),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_policy_and_progress_updates_keep_existing_controls_when_admitted() {
        let policy = PreviewCachePolicy::default();
        let mut model = CachePreferencesModel {
            saved: Some(Ok(policy.clone())),
            ..Default::default()
        };
        let mut pane = CachePreferencesPane::new(model.clone(), AppUiLocale::EnUs);
        let id = pane.panel.id();
        let capacity_id = pane.status.capacity;
        let mut changed = policy;
        changed.capacity_gib += 1;
        model.saved = Some(Ok(changed.clone()));
        pane.set_model(model.clone(), AppUiLocale::EnUs);
        assert_eq!(pane.panel.id(), id);
        let tree = WidgetTreeView::new(&mut pane.panel);
        let capacity = tree
            .get(capacity_id)
            .unwrap()
            .as_any()
            .unwrap()
            .downcast_ref::<NumberInput<i64>>()
            .unwrap();
        assert_eq!(capacity.committed_value(), changed.capacity_gib as i64);
        model.runtime.diagnostics.hits += 1;
        model.runtime.clear = PreviewCacheClearState::Pending;
        pane.set_model(model, AppUiLocale::EnUs);
        assert_eq!(pane.panel.id(), id);
        assert_eq!(pane.status.capacity, capacity_id);
    }
}
