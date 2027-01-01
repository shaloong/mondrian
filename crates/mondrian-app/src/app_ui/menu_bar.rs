//! App UI application menu bar.
//!
//! This module owns the product menu model, shortcut hints, state-aware row
//! availability, and the top-level menu bar widget used by the app UI
//! shell. Root layout, modal state, and native dialog resolution stay in
//! `app_ui::shell`.

use mondrian_editor_state::state::{PanelKind, WorkspacePreset};
use mondrian_editor_state::Action;
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_widgets::menu::{Dropdown, DropdownTriggerStyle, MenuItem, MenuItemKind};

use crate::app::product_action::SequenceTargetPayload;
use crate::app::ui_actions::{sequence_return_to_parent_action, sequence_switch_active_action};
use crate::app::AppState;
use crate::app_ui::action_availability::app_state_action_enabled;
use crate::app_ui::commands::{default_commands, AppUiCommandDescriptor};
use crate::app_ui::localization::{AppUiLocale, Localizer};
use crate::app_ui::shortcuts::{
    active_shortcuts, label_for_action, AppUiShortcut, AppUiShortcutOverride,
};
use crate::app_ui::workspace_layout::AppUiWorkspaceLayout;

/// Height reserved for the app UI top menu bar.
pub const MENU_BAR_HEIGHT: f32 = 24.0;

const MENU_BAR_TRIGGER_GAP: f32 = 2.0;
const MENU_BAR_LABEL_IDS: [&str; 6] = [
    "menu-file",
    "menu-edit",
    "menu-view",
    "menu-graphics",
    "menu-window",
    "menu-help",
];

/// Default Mondrian menu structure for app UI shells.
pub fn default_menu_items() -> Vec<(&'static str, Vec<MenuItem>)> {
    default_menu_items_with_shortcut_overrides(&[])
}

// Project labels once after merging all contributions, including nested menus.
fn menu_structure(state: Option<&AppState>) -> Vec<(&'static str, Vec<MenuItem>)> {
    let commands = default_commands();
    let command_menu_item = |id: &str| {
        let command = commands
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("unknown app UI command id {id}"));
        command_item(command)
    };
    vec![
        // ── File ────────────────────────────────────────────────────────
        (
            "文件",
            vec![
                command_menu_item("file.new_project"),
                command_menu_item("file.open_project"),
                command_menu_item("file.save_project"),
                command_menu_item("file.save_project_as"),
                MenuItem::separator(),
                command_menu_item("file.import_media").with_message_id("menu-import-media"),
                command_menu_item("panel.export").with_message_id("menu-export-settings"),
                {
                    let cancel = command_menu_item("file.cancel_portable_package_export");
                    if state.is_some_and(|state| {
                        cancel
                            .action()
                            .is_some_and(|action| app_state_action_enabled(action, state))
                    }) {
                        cancel
                    } else {
                        command_menu_item("file.export_portable_package")
                    }
                },
                MenuItem::separator(),
                command_menu_item("file.project_settings"),
                {
                    let mut sequence = vec![
                        command_menu_item("file.sequence_settings"),
                        command_menu_item("file.musical_time"),
                        MenuItem::separator(),
                    ];
                    sequence.extend(sequence_navigation_items(state));
                    MenuItem::submenu("序列", sequence).with_message_id("menu-sequences")
                },
                MenuItem::separator(),
                command_menu_item("file.close_project"),
            ],
        ),
        // ── Edit ────────────────────────────────────────────────────────
        (
            "编辑",
            vec![
                command_menu_item("edit.undo"),
                command_menu_item("edit.redo"),
                MenuItem::separator(),
                command_menu_item("edit.cut"),
                command_menu_item("edit.copy"),
                command_menu_item("edit.paste"),
                command_menu_item("edit.duplicate"),
                command_menu_item("edit.delete_selection"),
                MenuItem::separator(),
                command_menu_item("edit.select_all"),
                command_menu_item("edit.deselect_all"),
                MenuItem::separator(),
                command_menu_item("app.preferences"),
            ],
        ),
        // ── View ────────────────────────────────────────────────────────
        ("视图", {
            let capture = command_menu_item("viewer.capture_gallery_still");
            let mut rows = Vec::new();
            if state.is_none_or(|state| {
                capture.action().is_some_and(|action| app_state_action_enabled(action, state))
            }) {
                rows.extend([capture, MenuItem::separator()]);
            }
            rows.push(command_menu_item("view.toggle_fullscreen"));
            rows
        }),
        // ── Graphics ────────────────────────────────────────────────────
        (
            "图形",
            vec![
                command_menu_item("timeline.create_basic_title"),
                command_menu_item("timeline.create_timecode_title"),
                command_menu_item("timeline.create_numbers_title"),
                command_menu_item("timeline.create_clip_info_title"),
                command_menu_item("timeline.create_metadata_burn_in"),
            ],
        ),
        // ── Window ──────────────────────────────────────────────────────
        (
            "窗口",
            vec![
                MenuItem::new(
                    PanelKind::Assets.display_name(),
                    Action::TogglePanel(PanelKind::Assets),
                )
                .with_message_id("panel-assets"),
                MenuItem::new(
                    PanelKind::Viewer.display_name(),
                    Action::TogglePanel(PanelKind::Viewer),
                )
                .with_message_id("panel-viewer"),
                MenuItem::new(
                    PanelKind::Scopes.display_name(),
                    Action::TogglePanel(PanelKind::Scopes),
                )
                .with_message_id("panel-scopes"),
                MenuItem::new(
                    PanelKind::Timeline.display_name(),
                    Action::TogglePanel(PanelKind::Timeline),
                )
                .with_message_id("panel-timeline"),
                MenuItem::new(
                    PanelKind::Inspector.display_name(),
                    Action::TogglePanel(PanelKind::Inspector),
                )
                .with_message_id("panel-inspector"),
                MenuItem::new(
                    PanelKind::Mixer.display_name(),
                    Action::TogglePanel(PanelKind::Mixer),
                )
                .with_message_id("panel-mixer"),
                MenuItem::new(
                    PanelKind::Effects.display_name(),
                    Action::TogglePanel(PanelKind::Effects),
                )
                .with_message_id("panel-effects"),
                MenuItem::new(
                    PanelKind::NodeGraph.display_name(),
                    Action::TogglePanel(PanelKind::NodeGraph),
                )
                .with_message_id("panel-node-graph"),
                MenuItem::separator(),
                MenuItem::submenu(
                    "工作区",
                    vec![
                        command_menu_item("workspace.editing"),
                        command_menu_item("workspace.color"),
                        command_menu_item("workspace.audio"),
                        command_menu_item("workspace.compositing"),
                    ],
                )
                .with_message_id("menu-workspace"),
            ],
        ),
        // ── Help ────────────────────────────────────────────────────────
        ("帮助", vec![command_menu_item("app.about")]),
    ]
}

fn sequence_navigation_items(state: Option<&AppState>) -> Vec<MenuItem> {
    use super::project_prompt as prompt;
    let mut items = vec![
        MenuItem::new("新建序列…", prompt::action(prompt::NEW))
            .with_message_id("sequence-new-menu"),
        MenuItem::new("复制序列", prompt::action(prompt::DUPLICATE))
            .with_message_id("sequence-duplicate-menu"),
        MenuItem::new("重命名序列…", prompt::action(prompt::RENAME))
            .with_message_id("sequence-rename-menu"),
        MenuItem::new("删除序列…", prompt::action(prompt::DELETE))
            .with_message_id("sequence-delete-menu"),
        MenuItem::separator(),
        MenuItem::new("返回父序列", sequence_return_to_parent_action())
            .with_message_id("menu-return-parent-sequence"),
    ];
    if let Some(state) = state.filter(|state| !state.sequences().is_empty()) {
        items.push(MenuItem::separator());
        let mut name_counts = std::collections::HashMap::new();
        for sequence in state.sequences() {
            *name_counts.entry(sequence.name.as_str()).or_insert(0) += 1;
        }
        for (index, sequence) in state.sequences().iter().enumerate() {
            let label = if name_counts[sequence.name.as_str()] > 1 {
                format!("{} ({})", sequence.name, index + 1)
            } else {
                sequence.name.clone()
            };
            items.push(
                MenuItem::new(
                    label,
                    sequence_switch_active_action(SequenceTargetPayload {
                        sequence_id: sequence.id,
                    }),
                )
                .checked(state.active_sequence_id() == Some(sequence.id)),
            );
        }
    }
    items
}

/// Default Mondrian menu structure with user shortcut overrides applied.
pub fn default_menu_items_with_shortcut_overrides(
    overrides: &[AppUiShortcutOverride],
) -> Vec<(&'static str, Vec<MenuItem>)> {
    apply_shortcut_overrides_to_menu_items(menu_structure(None), overrides)
}

/// Default Mondrian menu structure with application-state availability applied.
///
/// Sequence choices use the current document; action availability is derived
/// through the same command admission as other menu rows.
pub fn default_menu_items_for_app_state(state: &AppState) -> Vec<(&'static str, Vec<MenuItem>)> {
    default_menu_items_for_app_state_with_shortcut_overrides(state, &[])
}

/// Default menu structure with state availability and shortcut overrides.
pub fn default_menu_items_for_app_state_with_shortcut_overrides(
    state: &AppState,
    overrides: &[AppUiShortcutOverride],
) -> Vec<(&'static str, Vec<MenuItem>)> {
    let mut items = menu_structure(Some(state))
        .into_iter()
        .map(|(label, items)| {
            (
                label,
                items
                    .into_iter()
                    .map(|item| apply_app_state_menu_availability(item, state))
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    use super::extensions::{self, Slot};
    for ((_, rows), menu) in items.iter_mut().zip(MENU_BAR_LABEL_IDS) {
        let slot = match menu {
            "menu-edit" => {
                rows.push(
                    MenuItem::submenu(
                        "自动化",
                        vec![
                            extensions::script_editor_item(),
                            extensions::macro_recording_item(),
                        ],
                    )
                    .with_message_id("menu-automation"),
                );
                Slot::Edit
            }
            "menu-view" => Slot::View,
            "menu-window" => Slot::Window,
            _ => continue,
        };
        extensions::append(rows, slot, state, AppUiLocale::ZhCn);
    }
    apply_shortcut_overrides_to_menu_items(items, overrides)
}

/// Apply shell-local checked state for panel visibility and workspace preset.
pub fn apply_shell_menu_checked_state(
    items: Vec<(&'static str, Vec<MenuItem>)>,
    workspace_preset: WorkspacePreset,
    workspace_layout: Option<&AppUiWorkspaceLayout>,
) -> Vec<(&'static str, Vec<MenuItem>)> {
    items
        .into_iter()
        .map(|(label, rows)| {
            let rows = rows
                .into_iter()
                .map(|item| {
                    apply_shell_menu_item_checked_state(item, workspace_preset, workspace_layout)
                })
                .collect();
            (label, rows)
        })
        .collect()
}

fn apply_shell_menu_item_checked_state(
    mut item: MenuItem,
    workspace_preset: WorkspacePreset,
    workspace_layout: Option<&AppUiWorkspaceLayout>,
) -> MenuItem {
    if let MenuItemKind::Submenu { children } = &item.kind {
        let children = children
            .iter()
            .cloned()
            .map(|child| {
                apply_shell_menu_item_checked_state(child, workspace_preset, workspace_layout)
            })
            .collect();
        item.kind = MenuItemKind::Submenu { children };
    }
    let checked = match item.action() {
        Some(Action::TogglePanel(panel)) => {
            Some(workspace_layout.is_some_and(|layout| layout.contains_panel(*panel)))
        }
        Some(Action::SwitchWorkspace(preset)) => Some(workspace_preset == *preset),
        _ => None,
    };
    if let Some(checked) = checked {
        return item.checked(checked);
    }
    item
}

fn apply_app_state_menu_availability(item: MenuItem, state: &AppState) -> MenuItem {
    let mut item = if item.action().is_none_or(|action| app_state_action_enabled(action, state)) {
        item
    } else {
        item.disabled()
    };
    if let MenuItemKind::Submenu { children } = &item.kind {
        let children = children
            .iter()
            .cloned()
            .map(|child| apply_app_state_menu_availability(child, state))
            .collect();
        item.kind = MenuItemKind::Submenu { children };
    }
    item
}

fn command_item(command: &AppUiCommandDescriptor) -> MenuItem {
    use mondrian_ui_core::widget::EditCommand;
    let item = match command.action() {
        Action::Cut => MenuItem::focused(command.menu_title, EditCommand::Cut),
        Action::Copy => MenuItem::focused(command.menu_title, EditCommand::Copy),
        Action::Paste => MenuItem::focused(command.menu_title, EditCommand::Paste),
        action => MenuItem::new(command.menu_title, action),
    };
    item.with_message_id(format!("command-{}", command.id.replace('.', "-")))
}

fn apply_shortcut_overrides_to_menu_items(
    mut items: Vec<(&'static str, Vec<MenuItem>)>,
    overrides: &[AppUiShortcutOverride],
) -> Vec<(&'static str, Vec<MenuItem>)> {
    fn apply(rows: &mut [MenuItem], shortcuts: &[AppUiShortcut]) {
        for row in rows {
            row.shortcut = row.action().and_then(|a| label_for_action(a, shortcuts));
            if let MenuItemKind::Submenu { children } = &mut row.kind {
                apply(children, shortcuts);
            }
        }
    }
    let shortcuts = active_shortcuts(overrides);
    for (_, rows) in &mut items {
        apply(rows, &shortcuts);
    }
    items
}

/// Horizontal menu bar wrapping dropdown widgets.
pub struct MenuBar {
    id: WidgetId,
    menus: Vec<Dropdown>,
    bounds: Rect,
    content_right: f32,
    locale: AppUiLocale,
}

impl Default for MenuBar {
    fn default() -> Self {
        Self::new(default_menu_items())
    }
}

impl MenuBar {
    /// Build a menu bar from explicit menu definitions.
    pub fn new(items: Vec<(&'static str, Vec<MenuItem>)>) -> Self {
        let menus = items
            .into_iter()
            .map(|(label, items)| {
                Dropdown::new(label, items).with_trigger_style(DropdownTriggerStyle::MenuBar)
            })
            .collect();
        Self {
            id: WidgetId::new(),
            menus,
            bounds: Rect::ZERO,
            content_right: 0.0,
            locale: AppUiLocale::ZhCn,
        }
    }

    /// Change menu language while retaining every Dropdown's open and focus state.
    pub fn set_locale(&mut self, locale: AppUiLocale) {
        self.locale = locale;
        self.apply_locale_labels();
        self.layout(self.bounds);
    }

    fn apply_locale_labels(&mut self) {
        let Ok(localizer) = Localizer::new(self.locale) else {
            return;
        };
        for (menu, message_id) in self.menus.iter_mut().zip(MENU_BAR_LABEL_IDS) {
            menu.set_label(localizer.text(message_id));
            menu.localize_item_labels(|message_id| {
                let floating = message_id
                    .strip_prefix("float/")
                    .map(|id| (id, "extension-float-tool"))
                    .or_else(|| {
                        message_id
                            .strip_prefix("float-separate/")
                            .map(|id| (id, "extension-float-separate"))
                    });
                if let Some((id, label)) = floating
                    && let Some(title) = super::extensions::menu_label(self.locale, id)
                {
                    return format!("{} · {title}", localizer.text(label));
                }
                super::extensions::menu_label(self.locale, message_id)
                    .unwrap_or_else(|| localizer.text(message_id))
            });
        }
    }

    /// Build a menu bar whose rows reflect the current application state.
    pub fn for_app_state(state: &AppState) -> Self {
        Self::new(default_menu_items_for_app_state(state))
    }

    /// Build a menu bar from app state and user shortcut overrides.
    pub fn for_app_state_with_shortcut_overrides(
        state: &AppState,
        overrides: &[AppUiShortcutOverride],
    ) -> Self {
        Self::new(default_menu_items_for_app_state_with_shortcut_overrides(
            state, overrides,
        ))
    }

    /// Refresh menu presentation data without replacing stable Widget identities.
    pub fn refresh_for_app_state_with_shortcut_overrides(
        &mut self,
        state: &AppState,
        overrides: &[AppUiShortcutOverride],
    ) {
        let definitions =
            default_menu_items_for_app_state_with_shortcut_overrides(state, overrides);
        if self.menus.len() != definitions.len() {
            self.menus = definitions
                .into_iter()
                .map(|(label, items)| {
                    Dropdown::new(label, items).with_trigger_style(DropdownTriggerStyle::MenuBar)
                })
                .collect();
            self.apply_locale_labels();
            self.layout(self.bounds);
            return;
        }
        for (menu, (label, items)) in self.menus.iter_mut().zip(definitions) {
            menu.set_model(label, items);
        }
        self.apply_locale_labels();
        self.layout(self.bounds);
    }

    /// Refresh shell-local checked state without rebuilding menu availability
    /// or shortcut labels.
    pub fn refresh_shell_checked_state(
        &mut self,
        workspace_preset: WorkspacePreset,
        workspace_layout: Option<&AppUiWorkspaceLayout>,
    ) {
        for panel in PanelKind::ALL {
            self.set_checked_for_action(
                &Action::TogglePanel(panel),
                workspace_layout.is_some_and(|layout| layout.contains_panel(panel)),
            );
        }
        for preset in [
            WorkspacePreset::Editing,
            WorkspacePreset::Color,
            WorkspacePreset::Audio,
            WorkspacePreset::Compositing,
        ] {
            self.set_checked_for_action(
                &Action::SwitchWorkspace(preset),
                workspace_preset == preset,
            );
        }
    }

    /// Current laid-out menu bar bounds.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    /// Width of all localized triggers, including the gaps between them.
    pub(crate) fn preferred_width(&self) -> f32 {
        self.menus
            .iter()
            .map(|menu| menu.measure(LayoutConstraint::LOOSE).width.ceil())
            .sum::<f32>()
            + self.menus.len().saturating_sub(1) as f32 * MENU_BAR_TRIGGER_GAP
    }

    /// Right edge of the last laid-out menu trigger.
    pub(crate) fn content_right(&self) -> f32 {
        self.content_right
    }

    /// Whether a point lands on an actual menu trigger, excluding unused menu
    /// bar allocation so the surrounding titlebar can remain draggable.
    pub(crate) fn trigger_hit_test(&self, point: Point) -> bool {
        self.trigger_index_at(point).is_some()
    }

    /// Return checked state for the first row matching an action.
    #[cfg(test)]
    pub(crate) fn checked_for_action(&self, action: &Action) -> Option<bool> {
        self.menus.iter().find_map(|menu| menu.checked_for_action(action))
    }

    fn open_menu_index(&self) -> Option<usize> {
        self.menus.iter().position(Dropdown::is_open)
    }

    pub(crate) fn set_macro_recording(&mut self, recording: bool) {
        self.set_checked_for_action(
            &super::extensions::macro_recording::toggle_action(),
            recording,
        );
    }

    fn set_checked_for_action(&mut self, action: &Action, checked: bool) {
        for menu in &mut self.menus {
            menu.set_checked_for_action(action, checked);
        }
    }

    fn trigger_index_at(&self, position: Point) -> Option<usize> {
        self.menus.iter().position(|menu| menu.trigger_contains(position))
    }

    fn close_other_menus(&mut self, target: usize, ctx: &mut EventContext) {
        for (index, menu) in self.menus.iter_mut().enumerate() {
            if index != target {
                menu.close_menu(ctx);
            }
        }
    }

    fn switch_open_menu_to(&mut self, target: usize, ctx: &mut EventContext) {
        self.close_other_menus(target, ctx);
        self.menus[target].open_menu(ctx);
    }

    fn coordinate_pointer_switch(
        &mut self,
        event: &UiEvent,
        ctx: &mut EventContext,
    ) -> EventResult {
        let position = match event {
            UiEvent::MouseMove { position, .. }
            | UiEvent::MouseDown { position, button: MouseButton::Left, .. } => *position,
            _ => return EventResult::Ignored,
        };
        if let (Some(open), Some(target)) =
            (self.open_menu_index(), self.trigger_index_at(position))
            && open != target
        {
            self.switch_open_menu_to(target, ctx);
            return EventResult::Handled;
        }
        EventResult::Ignored
    }
}

impl Widget for MenuBar {
    fn is_command_menu(&self) -> bool {
        true
    }

    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, _constraint: LayoutConstraint) -> Size {
        Size::new(600.0, MENU_BAR_HEIGHT)
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.content_right = bounds.x;
        if self.menus.is_empty() {
            return;
        }
        let mut x = bounds.x;
        for menu in &mut self.menus {
            if x >= bounds.x + bounds.width {
                menu.layout(Rect::new(x, bounds.y, 0.0, MENU_BAR_HEIGHT));
                continue;
            }
            let preferred = menu.measure(LayoutConstraint::LOOSE).width;
            let remaining = (bounds.x + bounds.width - x).max(0.0);
            let width = preferred.min(remaining);
            menu.layout(Rect::new(x, bounds.y, width, MENU_BAR_HEIGHT));
            if width > 0.0 {
                self.content_right = x + width;
            }
            x += width + MENU_BAR_TRIGGER_GAP;
        }
    }

    fn before_child_event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        self.coordinate_pointer_switch(event, ctx)
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if self.coordinate_pointer_switch(event, ctx) == EventResult::Handled {
            return EventResult::Handled;
        }

        for menu in &mut self.menus {
            if menu.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        if let UiEvent::KeyDown { key: KeyCode::Left | KeyCode::Right, modifiers } = event
            && *modifiers == Modifiers::none()
            && let Some(open) = self.open_menu_index()
        {
            let reverse = matches!(event, UiEvent::KeyDown { key: KeyCode::Left, .. });
            let count = self.menus.len();
            let next = (1..=count)
                .map(|step| {
                    if reverse {
                        (open + count - step) % count
                    } else {
                        (open + step) % count
                    }
                })
                .find(|index| self.menus[*index].can_focus());
            if let Some(next) = next {
                self.switch_open_menu_to(next, ctx);
            }
            return EventResult::Handled;
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        let bar_bg = Rect::new(
            self.bounds.x,
            self.bounds.y,
            self.bounds.width,
            MENU_BAR_HEIGHT,
        );
        ctx.encoder.draw_rect(bar_bg, ctx.theme.colors.titlebar, 0.0);
        for menu in &self.menus {
            menu.paint(ctx);
        }
    }

    fn paint_overlay(&self, ctx: &mut PaintContext) {
        for menu in &self.menus {
            menu.paint_overlay(ctx);
        }
    }

    fn overlay_hit_test(&self, point: Point) -> bool {
        self.menus.iter().any(|menu| menu.overlay_hit_test(point))
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        self.menus.len()
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        self.menus.get(index).map(|menu| menu as &dyn Widget)
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        self.menus.get_mut(index).map(|menu| menu as &mut dyn Widget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_switch_updates_retained_menu_triggers_and_layout() {
        let mut menu = MenuBar::default();
        menu.layout(Rect::new(0.0, 0.0, 900.0, MENU_BAR_HEIGHT));
        let identities = menu.menus.iter().map(Widget::id).collect::<Vec<_>>();
        assert_eq!(menu.menus[0].label(), "文件");

        menu.set_locale(AppUiLocale::EnUs);
        assert_eq!(
            menu.menus.iter().map(Dropdown::label).collect::<Vec<_>>(),
            ["File", "Edit", "View", "Graphics", "Window", "Help"]
        );
        assert_eq!(menu.menus[0].items()[0].label, "New Project...");
        let file = menu.menus[0].items();
        assert!(file.iter().any(|item| item.label == "Import Media…" && item.has_command()));
        assert!(file.iter().any(|item| item.label == "Export…" && item.has_command()));
        let sequence = file
            .iter()
            .find(|item| item.message_id.as_deref() == Some("menu-sequences"))
            .expect("sequence");
        let MenuItemKind::Submenu { children } = &sequence.kind else {
            panic!("expected sequence submenu");
        };
        assert!(children[0].label.starts_with("Sequence Settings"));
        assert_eq!(menu.menus[4].items()[0].label, "Assets");
        assert_eq!(
            menu.menus.iter().map(Widget::id).collect::<Vec<_>>(),
            identities
        );
        assert!(menu.trigger_index_at(trigger_point(&menu, 4)).is_some());

        menu.refresh_for_app_state_with_shortcut_overrides(&AppState::new(), &[]);
        assert_eq!(menu.menus[0].label(), "File");
        assert_eq!(menu.menus[0].items()[0].label, "New Project...");
        menu.set_locale(AppUiLocale::Pseudo);
        assert!(menu.menus[0].label().starts_with('⟦'));
        assert!(menu.menus[0].items()[0].label.starts_with('⟦'));
    }

    fn tt(frame: i64, time_base: mondrian_core::Rational) -> mondrian_core::TimelineTime {
        let numerator = frame.checked_mul(time_base.num).expect("test time fits i64");
        mondrian_core::TimelineTime::new(numerator, time_base.den).expect("valid test time")
    }
    use crate::app::ui_actions::{APP_SHELL_ABOUT, APP_SHELL_NAMESPACE};
    use crate::app::SelectedClipRef;
    use crate::app_ui::test_utils::{
        event_ctx, expected_shortcut, DummyFocus, DummyShortcut, DummyTooltip,
    };
    use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation, PropertyValue};
    use mondrian_core::types::{AssetId, TrackId};
    use mondrian_timeline::clip::{Clip, Transform2D};
    use mondrian_timeline::sequence::Sequence;
    use mondrian_ui_core::EventRequests;
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    fn menu_mouse_down(
        menu: &mut MenuBar,
        ctx: &mut EventContext<'_>,
        position: Point,
    ) -> EventResult {
        menu.event(
            &UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            ctx,
        )
    }

    fn menu_mouse_up(
        menu: &mut MenuBar,
        ctx: &mut EventContext<'_>,
        position: Point,
    ) -> EventResult {
        menu.event(
            &UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            ctx,
        )
    }

    fn click_menu(menu: &mut MenuBar, ctx: &mut EventContext<'_>, position: Point) {
        menu_mouse_down(menu, ctx, position);
        menu_mouse_up(menu, ctx, position);
    }

    fn press_enter(menu: &mut MenuBar, ctx: &mut EventContext<'_>) -> EventResult {
        menu.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            ctx,
        )
    }

    fn trigger_point(menu: &MenuBar, index: usize) -> Point {
        let right = (menu.bounds.x + menu.bounds.width).ceil() as i32;
        for x in menu.bounds.x.floor() as i32..=right {
            let point = Point::new(x as f32 + 0.5, menu.bounds.y + MENU_BAR_HEIGHT * 0.5);
            if menu.trigger_index_at(point) == Some(index) {
                return point;
            }
        }
        panic!("missing trigger point for menu index {index}");
    }

    fn menu_item<'a>(
        menu_items: &'a [(&'static str, Vec<MenuItem>)],
        menu_label: &str,
        item_label: &str,
    ) -> &'a MenuItem {
        menu_items
            .iter()
            .find_map(|(label, items)| (*label == menu_label).then_some(items))
            .and_then(|items| items.iter().find(|item| item.label == item_label))
            .unwrap_or_else(|| panic!("missing {menu_label}/{item_label} menu item"))
    }

    fn menu_item_deep<'a>(
        menu_items: &'a [(&'static str, Vec<MenuItem>)],
        menu_label: &str,
        item_label: &str,
    ) -> &'a MenuItem {
        fn search_deep<'a>(items: &'a [MenuItem], label: &str) -> Option<&'a MenuItem> {
            for item in items {
                if item.label == label {
                    return Some(item);
                }
                if let MenuItemKind::Submenu { children } = &item.kind
                    && let Some(found) = search_deep(children, label)
                {
                    return Some(found);
                }
            }
            None
        }
        let items = menu_items
            .iter()
            .find(|(label, _)| *label == menu_label)
            .map(|(_, items)| items)
            .unwrap_or_else(|| panic!("missing menu {menu_label}"));
        search_deep(items, item_label)
            .unwrap_or_else(|| panic!("missing {menu_label}/{item_label} menu item"))
    }

    fn submenu_item<'a>(
        menu_items: &'a [(&'static str, Vec<MenuItem>)],
        menu_label: &str,
        submenu_label: &str,
        item_label: &str,
    ) -> &'a MenuItem {
        let items = menu_items
            .iter()
            .find(|(label, _)| *label == menu_label)
            .map(|(_, items)| items)
            .unwrap_or_else(|| panic!("missing menu {menu_label}"));
        let submenu = items
            .iter()
            .find(|item| item.label == submenu_label)
            .unwrap_or_else(|| panic!("missing submenu {menu_label}/{submenu_label}"));
        match &submenu.kind {
            MenuItemKind::Submenu { children } => {
                children.iter().find(|item| item.label == item_label).unwrap_or_else(|| {
                    panic!("missing {menu_label}/{submenu_label}/{item_label} menu item")
                })
            }
            _ => panic!("{menu_label}/{submenu_label} is not a submenu"),
        }
    }

    fn state_with_selected_clip() -> AppState {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("编辑");
        let tb = sequence.time_base();
        let track_id = sequence.video_tracks[0].id;
        let clip = Clip::new(AssetId::new(), tt(10, tb), tt(20, tb)).expect("valid clip");
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).expect("add clip");
        state.test_set_sequence(Some(sequence));
        state.selection.selected_clips =
            vec![SelectedClipRef { track_id, is_video_track: true, clip_id }];
        state
    }

    #[test]
    fn nested_selection_prompt_commits_once_and_blocks_referenced_deletion() {
        use crate::app_ui::project_prompt as prompt;
        use crate::app_ui::shell::AppUiAppRoot;
        let mut state = state_with_selected_clip();
        let mut root = AppUiAppRoot::from_app_state(&state);
        let generation = state.project_author_generation();
        let parent = state.active_sequence_id().expect("parent");
        assert!(root.project_prompt_action(prompt::NEST, &state).is_none());
        let action = root.project_prompt_action(prompt::CONFIRM, &state).expect("nest selection");
        state.dispatch_action(action).expect("nest");
        assert_eq!(state.project_author_generation(), generation + 1);
        let child = state.sequences().iter().find(|s| s.id != parent).expect("child").id;
        state.open_nested_sequence(child).expect("enter nested");
        let items = default_menu_items_for_app_state(&state);
        assert!(!submenu_item(&items, "文件", "序列", "删除序列…").enabled);
        assert!(state.return_to_parent_sequence().expect("return"));
        assert_eq!(state.active_sequence_id(), Some(parent));
        assert!(state.undo_timeline().expect("undo"));
        assert_eq!(state.sequences().len(), 1);
    }

    #[test]
    fn sequence_menu_actions_use_current_targets_and_do_not_author_canceled_edits() {
        use crate::app_ui::project_prompt as prompt;
        use crate::app_ui::shell::AppUiAppRoot;
        let mut state = state_with_selected_clip();
        let mut root = AppUiAppRoot::from_app_state(&state);
        let original = state.active_sequence_id().expect("original");
        let items = default_menu_items_for_app_state(&state);
        assert!(!submenu_item(&items, "文件", "序列", "删除序列…").enabled);
        assert_eq!(
            submenu_item(&items, "文件", "序列", "新建序列…").action(),
            Some(&prompt::action(prompt::NEW))
        );
        assert!(root.project_prompt_action(prompt::NEW, &state).is_none());
        let action = root.project_prompt_action(prompt::CONFIRM, &state).expect("create");
        state.dispatch_action(action).expect("create sequence");
        let created = state.active_sequence_id().expect("created");
        assert_ne!(created, original);
        let action = root.project_prompt_action(prompt::DUPLICATE, &state).expect("copy");
        state.dispatch_action(action).expect("copy sequence");
        assert_ne!(state.active_sequence_id(), Some(created));
        assert_eq!(state.sequences().len(), 3);
        root.project_prompt_action(prompt::DELETE, &state);
        state.switch_active_sequence(created).expect("switch");
        assert!(root.project_prompt_action(prompt::CONFIRM, &state).is_none());
        assert_eq!(state.sequences().len(), 3);
        root.project_prompt_action(prompt::DELETE, &state);
        let action = root.project_prompt_action(prompt::CONFIRM, &state).expect("delete");
        state.dispatch_action(action).expect("remove");
        assert!(state.sequence_by_id(created).is_none());
        assert!(state.undo_timeline().expect("undo delete"));
        assert!(state.sequence_by_id(created).is_some());
    }

    #[test]
    fn default_menu_bar_exposes_primary_menu_groups() {
        let menu = MenuBar::default();
        let menu_items = default_menu_items();

        assert_eq!(menu.child_count(), 6);
        assert_eq!(
            menu_items.iter().map(|(label, _)| *label).collect::<Vec<_>>(),
            vec!["文件", "编辑", "视图", "图形", "窗口", "帮助"]
        );
        assert_eq!(
            menu_item(&menu_items, "图形", "基础标题").action(),
            Some(&crate::app::ui_actions::timeline_create_basic_title_action())
        );
        let items = default_menu_items_for_app_state(&AppState::new());
        assert!(!items
            .iter()
            .flat_map(|(_, rows)| rows)
            .any(|item| item.action() == Some(&super::super::extensions::manager_action())));
    }

    #[test]
    fn default_menu_items_expose_all_panels_and_builtin_workspaces() {
        let menu_items = default_menu_items();
        let window_items = menu_items
            .iter()
            .find_map(|(label, items)| (*label == "窗口").then_some(items))
            .expect("window menu");

        assert_eq!(
            menu_item(&menu_items, "文件", "导出设置...").action(),
            Some(&crate::app_ui::panels::DetailPage::Overview.action())
        );
        for panel in PanelKind::ALL {
            assert!(
                window_items
                    .iter()
                    .any(|item| item.action() == Some(&Action::TogglePanel(panel))),
                "missing panel menu item for {panel:?}"
            );
        }
        fn any_deep(items: &[MenuItem], action: &Action) -> bool {
            items.iter().any(|item| {
                if item.action() == Some(action) {
                    return true;
                }
                if let MenuItemKind::Submenu { children } = &item.kind {
                    return any_deep(children, action);
                }
                false
            })
        }
        for preset in [
            WorkspacePreset::Editing,
            WorkspacePreset::Color,
            WorkspacePreset::Audio,
            WorkspacePreset::Compositing,
        ] {
            assert!(
                any_deep(window_items, &Action::SwitchWorkspace(preset)),
                "missing window/workspace menu item for {preset:?}"
            );
        }
    }

    #[test]
    fn shell_menu_checked_state_marks_visible_panels_and_current_workspace() {
        let layout = AppUiWorkspaceLayout::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(AppUiWorkspaceLayout::Panel {
                kind: PanelKind::Assets,
                active_index: 0,
                hidden_tabs: Vec::new(),
                tabs: vec![PanelKind::Assets, PanelKind::Effects],
            }),
            second: Box::new(AppUiWorkspaceLayout::Panel {
                kind: PanelKind::Viewer,
                active_index: 0,
                hidden_tabs: Vec::new(),
                tabs: vec![PanelKind::Viewer],
            }),
        };

        let menu_items = apply_shell_menu_checked_state(
            default_menu_items(),
            WorkspacePreset::Editing,
            Some(&layout),
        );

        assert_eq!(menu_item(&menu_items, "窗口", "素材").checked, Some(true));
        assert_eq!(menu_item(&menu_items, "窗口", "效果").checked, Some(true));
        assert_eq!(menu_item(&menu_items, "窗口", "预览").checked, Some(true));
        assert_eq!(
            menu_item(&menu_items, "窗口", "时间线").checked,
            Some(false)
        );
        assert_eq!(
            submenu_item(&menu_items, "窗口", "工作区", "基础").checked,
            Some(true)
        );
        assert_eq!(
            submenu_item(&menu_items, "窗口", "工作区", "调色").checked,
            Some(false)
        );
    }

    #[test]
    fn shell_menu_checked_state_reflects_hidden_grouped_tabs_in_custom_layout() {
        let layout = AppUiWorkspaceLayout::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(AppUiWorkspaceLayout::Panel {
                kind: PanelKind::Assets,
                active_index: 0,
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

        let menu_items = apply_shell_menu_checked_state(
            default_menu_items(),
            WorkspacePreset::Custom,
            Some(&layout),
        );

        assert_eq!(menu_item(&menu_items, "窗口", "素材").checked, Some(true));
        assert_eq!(menu_item(&menu_items, "窗口", "效果").checked, Some(false));
        assert_eq!(menu_item(&menu_items, "窗口", "预览").checked, Some(true));
        assert_eq!(
            submenu_item(&menu_items, "窗口", "工作区", "基础").checked,
            Some(false)
        );
        assert_eq!(menu_item(&menu_items, "文件", "导出设置...").checked, None);
    }

    #[test]
    fn app_ui_window_menu_excludes_project_browser_and_console_panels() {
        let menu_items = default_menu_items();
        let window_items = menu_items
            .iter()
            .find_map(|(label, items)| (*label == "窗口").then_some(items))
            .expect("window menu");

        let labels = window_items
            .iter()
            .filter(|item| !item.is_separator())
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();

        assert!(
            !labels.iter().any(|label| *label == "Project" || *label == "Console"),
            "app UI product panels should not reintroduce project-browser or console entries"
        );
        assert!(
            labels.contains(&"素材"),
            "project media belongs in the Assets panel"
        );
    }

    #[test]
    fn default_menu_items_are_text_only_without_icons() {
        let menu_items = default_menu_items();

        for (menu_label, items) in &menu_items {
            for item in items {
                if item.is_separator() {
                    continue;
                }
                assert!(
                    item.icon.is_none(),
                    "{}/{} should stay text-only in the product menu",
                    menu_label,
                    item.label
                );
            }
        }
    }

    #[test]
    fn default_menu_items_keep_expected_text_rows_after_icon_removal() {
        let menu_items = default_menu_items();

        for (menu_label, item_label) in [
            ("文件", "新建项目..."),
            ("文件", "保存"),
            ("编辑", "撤销"),
            ("编辑", "重做"),
            ("编辑", "剪切"),
            ("窗口", "时间线"),
            ("窗口", "效果"),
            ("帮助", "关于"),
        ] {
            assert!(
                menu_item(&menu_items, menu_label, item_label).icon.is_none(),
                "{menu_label}/{item_label} should stay text-only"
            );
        }
    }

    #[test]
    fn project_view_menu_keeps_gallery_capture_available() {
        let mut state = AppState::new();
        state.test_set_sequence(Some(mondrian_timeline::Sequence::new("Edit")));
        let menus = default_menu_items_for_app_state(&state);
        let capture = menu_item(&menus, "视图", "捕获 Gallery Still");
        assert!(capture.enabled);
        assert_eq!(
            capture.action(),
            Some(&crate::app::ui_actions::app_shell_gallery_capture_current_action())
        );
    }

    #[test]
    fn browsing_menus_omit_inert_and_maintenance_commands() {
        let items = default_menu_items_for_app_state(&AppState::new());
        let labels: Vec<_> = items
            .iter()
            .flat_map(|(_, rows)| rows.iter().map(|row| row.label.as_str()))
            .collect();
        for absent in [
            "文件夹...",
            "捕获 Gallery Still",
            "Reload Extensions",
            "取消项目打包",
        ] {
            assert!(!labels.contains(&absent));
        }
        assert_eq!(
            labels.iter().filter(|label| **label == "导出设置...").count(),
            1
        );
    }

    #[test]
    fn project_settings_menu_row_dispatches_the_registered_command() {
        let menu_items = default_menu_items();
        let item = menu_item(&menu_items, "文件", "项目设置...");

        assert_eq!(
            item.action(),
            Some(&crate::app::ui_actions::app_shell_project_settings_action())
        );
        assert!(item.enabled);
        assert!(item.has_command());
    }

    #[test]
    fn window_menu_lists_each_panel_once() {
        let menu_items = default_menu_items();
        let window_items = menu_items
            .iter()
            .find(|(label, _)| *label == "窗口")
            .map(|(_, items)| items)
            .expect("missing window menu");

        for panel in [
            PanelKind::Assets,
            PanelKind::Viewer,
            PanelKind::Scopes,
            PanelKind::Timeline,
            PanelKind::Inspector,
            PanelKind::Effects,
            PanelKind::NodeGraph,
        ] {
            let count =
                window_items.iter().filter(|item| item.label == panel.display_name()).count();
            assert_eq!(count, 1, "窗口/{} should appear once", panel.display_name());
        }
    }

    #[test]
    fn default_menu_items_show_registered_shortcut_hints() {
        let menu_items = default_menu_items();

        for (menu_label, item_label, shortcut) in [
            ("文件", "保存", "Ctrl+S"),
            ("文件", "关闭项目", "Ctrl+W"),
            ("编辑", "撤销", "Ctrl+Z"),
            ("编辑", "重做", "Ctrl+Shift+Z"),
            ("编辑", "剪切", "Ctrl+X"),
            ("编辑", "复制", "Ctrl+C"),
            ("编辑", "粘贴", "Ctrl+V"),
            ("编辑", "创建副本", "Ctrl+D"),
            ("编辑", "全选", "Ctrl+A"),
            ("编辑", "取消选择", "Esc"),
            ("编辑", "删除所选", "Delete"),
            ("视图", "切换全屏", "F11"),
            ("文件", "导出设置...", "Ctrl+Alt+X"),
        ] {
            let expected = expected_shortcut(shortcut);
            assert_eq!(
                menu_item(&menu_items, menu_label, item_label).shortcut.as_deref(),
                Some(expected.as_str()),
                "{menu_label}/{item_label} should show {shortcut}"
            );
        }

        for (panel_label, shortcut) in [
            ("预览", "Ctrl+Alt+V"),
            ("时间线", "Ctrl+Alt+T"),
            ("检查器", "Ctrl+Alt+I"),
            ("素材", "Ctrl+Alt+A"),
            ("效果", "Ctrl+Alt+E"),
            ("节点图", "Ctrl+Alt+G"),
        ] {
            let expected = expected_shortcut(shortcut);
            assert_eq!(
                menu_item(&menu_items, "窗口", panel_label).shortcut.as_deref(),
                Some(expected.as_str()),
                "窗口/{panel_label} should show {shortcut}"
            );
        }

        for (workspace_label, shortcut) in [
            ("基础", "Ctrl+Alt+1"),
            ("调色", "Ctrl+Alt+2"),
            ("音频", "Ctrl+Alt+3"),
            ("特效", "Ctrl+Alt+4"),
        ] {
            let expected = expected_shortcut(shortcut);
            assert_eq!(
                submenu_item(&menu_items, "窗口", "工作区", workspace_label).shortcut.as_deref(),
                Some(expected.as_str()),
                "窗口/工作区/{workspace_label} should show {shortcut}"
            );
        }
    }

    #[test]
    fn menu_shortcut_hints_follow_user_overrides() {
        let overrides = vec![
            AppUiShortcutOverride {
                id: "file.save_project".to_owned(),
                binding: Some(crate::app_ui::shortcuts::AppUiShortcutBinding {
                    key: crate::app_ui::shortcuts::AppUiShortcutKey::S,
                    ctrl: true,
                    alt: true,
                    shift: false,
                    meta: false,
                }),
            },
            AppUiShortcutOverride { id: "panel.inspector".to_owned(), binding: None },
        ];
        let menu_items = default_menu_items_with_shortcut_overrides(&overrides);

        let expected = expected_shortcut("Ctrl+Alt+S");
        assert_eq!(
            menu_item(&menu_items, "文件", "保存").shortcut.as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            menu_item(&menu_items, "窗口", "检查器").shortcut.as_deref(),
            None
        );
    }

    #[test]
    fn submenu_shortcut_hints_follow_user_overrides() {
        let overrides = vec![AppUiShortcutOverride {
            id: "workspace.color".to_owned(),
            binding: Some(crate::app_ui::shortcuts::AppUiShortcutBinding {
                key: crate::app_ui::shortcuts::AppUiShortcutKey::Digit8,
                ctrl: true,
                alt: true,
                shift: true,
                meta: false,
            }),
        }];
        let menu_items = default_menu_items_with_shortcut_overrides(&overrides);

        let expected = expected_shortcut("Ctrl+Alt+Shift+8");
        assert_eq!(
            submenu_item(&menu_items, "窗口", "工作区", "调色").shortcut.as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn menu_bar_triggers_stay_inside_layout_bounds() {
        let mut menu = MenuBar::default();
        menu.layout(Rect::new(100.0, 0.0, 500.0, MENU_BAR_HEIGHT));

        assert!(menu.trigger_index_at(Point::new(100.5, 12.0)).is_some());
        assert_eq!(menu.trigger_index_at(Point::new(600.5, 14.0)), None);
    }

    #[test]
    fn menu_bar_triggers_use_compact_content_widths() {
        let mut menu = MenuBar::default();
        menu.layout(Rect::new(0.0, 0.0, 720.0, MENU_BAR_HEIGHT));

        let help_trigger = trigger_point(&menu, menu.child_count() - 1);

        assert!(
            help_trigger.x < 360.0,
            "menu triggers should not be evenly stretched across the title bar"
        );
        assert_eq!(menu.trigger_index_at(Point::new(560.0, 12.0)), None);
    }

    #[test]
    fn app_state_menu_items_disable_project_actions_without_project() {
        let state = AppState::new();
        let menu_items = default_menu_items_for_app_state(&state);

        assert!(menu_item(&menu_items, "文件", "新建项目...").enabled);
        assert!(menu_item(&menu_items, "文件", "打开项目...").enabled);
        assert!(!menu_item_deep(&menu_items, "文件", "媒体...").enabled);
        assert!(!menu_item(&menu_items, "文件", "保存").enabled);
        assert!(!menu_item(&menu_items, "文件", "另存为...").enabled);
        assert!(!menu_item_deep(&menu_items, "文件", "打包项目...").enabled);
        assert!(!menu_item(&menu_items, "文件", "关闭项目").enabled);
        assert!(!menu_item(&menu_items, "编辑", "撤销").enabled);
        assert!(!menu_item(&menu_items, "编辑", "重做").enabled);
        assert!(!menu_item(&menu_items, "编辑", "剪切").enabled);
        assert!(!menu_item(&menu_items, "编辑", "复制").enabled);
        assert!(!menu_item(&menu_items, "编辑", "粘贴").enabled);
        assert!(!menu_item(&menu_items, "编辑", "创建副本").enabled);
        assert!(!menu_item(&menu_items, "编辑", "全选").enabled);
        assert!(!menu_item(&menu_items, "编辑", "取消选择").enabled);
        assert!(!menu_item(&menu_items, "编辑", "删除所选").enabled);
    }

    #[test]
    fn app_state_menu_items_enable_draft_project_actions() {
        let mut state = AppState::new();
        state.test_set_sequence(Some(mondrian_timeline::sequence::Sequence::new("Draft")));

        let menu_items = default_menu_items_for_app_state(&state);

        assert!(menu_item_deep(&menu_items, "文件", "媒体...").enabled);
        assert!(menu_item(&menu_items, "文件", "保存").enabled);
        assert!(menu_item(&menu_items, "文件", "另存为...").enabled);
        assert!(menu_item_deep(&menu_items, "文件", "打包项目...").enabled);
        assert!(menu_item(&menu_items, "文件", "关闭项目").enabled);
    }

    #[test]
    fn app_state_menu_items_enable_project_file_actions_for_open_project() {
        let mut state = AppState::new();
        state.test_set_sequence(Some(mondrian_timeline::sequence::Sequence::new("编辑")));
        state.test_set_project_path(PathBuf::from("E:/projects/edit.mdp"));

        let menu_items = default_menu_items_for_app_state(&state);

        assert!(menu_item(&menu_items, "文件", "保存").enabled);
        assert!(menu_item(&menu_items, "文件", "另存为...").enabled);
        assert!(menu_item(&menu_items, "文件", "关闭项目").enabled);
    }

    #[test]
    fn sequence_menu_exposes_switch_and_return_actions_from_current_document() {
        let mut state = AppState::new();
        let parent = mondrian_timeline::sequence::Sequence::new("Parent");
        let child = mondrian_timeline::sequence::Sequence::new("Nested");
        let parent_id = parent.id;
        let child_id = child.id;
        state.test_set_sequences(vec![parent, child]);
        state.test_set_active_sequence(child_id);
        state.test_set_navigation_stack(vec![parent_id]);

        let menu_items = default_menu_items_for_app_state(&state);
        let parent_row = submenu_item(&menu_items, "文件", "序列", "Parent");
        let nested_row = submenu_item(&menu_items, "文件", "序列", "Nested");
        let return_row = submenu_item(&menu_items, "文件", "序列", "返回父序列");
        assert_eq!(
            parent_row.action(),
            Some(&sequence_switch_active_action(SequenceTargetPayload {
                sequence_id: parent_id
            }))
        );
        assert!(parent_row.enabled);
        assert_eq!(nested_row.checked, Some(true));
        assert!(return_row.enabled);
        state
            .dispatch_action(return_row.action().unwrap().clone())
            .expect("return to parent");
        assert_eq!(state.active_sequence_id(), Some(parent_id));
        let menu_items = default_menu_items_for_app_state(&state);
        assert_eq!(
            submenu_item(&menu_items, "文件", "序列", "Parent").checked,
            Some(true)
        );
        assert!(!submenu_item(&menu_items, "文件", "序列", "返回父序列").enabled);
    }

    #[test]
    fn app_state_menu_items_track_undo_redo_history() {
        let mut state = AppState::new();
        let before = mondrian_timeline::sequence::Sequence::new("编辑");
        let sequence_id = before.id;
        let settings = before.settings.clone();
        state.test_set_sequence(Some(before));
        state
            .update_sequence_identity_and_settings(sequence_id, "Edit renamed", settings)
            .expect("rename Sequence");

        let menu_items = default_menu_items_for_app_state(&state);
        assert!(menu_item(&menu_items, "编辑", "撤销").enabled);
        assert!(!menu_item(&menu_items, "编辑", "重做").enabled);

        assert!(state.undo_timeline().expect("undo should succeed"));
        let menu_items = default_menu_items_for_app_state(&state);
        assert!(!menu_item(&menu_items, "编辑", "撤销").enabled);
        assert!(menu_item(&menu_items, "编辑", "重做").enabled);
    }

    #[test]
    fn app_state_menu_items_enable_cut_copy_for_selected_clip() {
        let mut state = state_with_selected_clip();
        state.seek(15).expect("seek");

        let menu_items = default_menu_items_for_app_state(&state);

        assert!(menu_item(&menu_items, "编辑", "剪切").enabled);
        assert!(menu_item(&menu_items, "编辑", "复制").enabled);
        assert!(!menu_item(&menu_items, "编辑", "粘贴").enabled);
        assert!(menu_item(&menu_items, "编辑", "创建副本").enabled);
        assert!(menu_item(&menu_items, "编辑", "全选").enabled);
        assert!(menu_item(&menu_items, "编辑", "取消选择").enabled);
        assert!(menu_item(&menu_items, "编辑", "删除所选").enabled);
    }

    #[test]
    fn app_state_menu_items_disable_cut_for_locked_selected_track() {
        let mut state = state_with_selected_clip();
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;

        let menu_items = default_menu_items_for_app_state(&state);

        assert!(!menu_item(&menu_items, "编辑", "剪切").enabled);
        assert!(menu_item(&menu_items, "编辑", "复制").enabled);
        assert!(!menu_item(&menu_items, "编辑", "创建副本").enabled);
        assert!(!menu_item(&menu_items, "编辑", "删除所选").enabled);
    }

    #[test]
    fn app_state_menu_items_disable_delete_for_stale_selected_track() {
        let mut state = state_with_selected_clip();
        state.selection.selected_clips.clear();
        state.selection.selected_track_ids = vec![TrackId::new()];

        let menu_items = default_menu_items_for_app_state(&state);

        assert!(!app_state_action_enabled(&Action::DeleteSelection, &state));
        assert!(!app_state_action_enabled(
            &Action::RippleDeleteSelection,
            &state
        ));
        assert!(!menu_item(&menu_items, "编辑", "删除所选").enabled);
    }

    #[test]
    fn app_state_menu_items_disable_delete_for_last_track_targets() {
        let mut state = AppState::new();
        let sequence = Sequence::new("single-track");
        let video_track_ids =
            sequence.video_tracks.iter().map(|track| track.id).collect::<Vec<_>>();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_track_ids = video_track_ids;

        let menu_items = default_menu_items_for_app_state(&state);

        assert!(!app_state_action_enabled(&Action::DeleteSelection, &state));
        assert!(!app_state_action_enabled(
            &Action::RippleDeleteSelection,
            &state
        ));
        assert!(!menu_item(&menu_items, "编辑", "删除所选").enabled);
    }

    #[test]
    fn app_state_menu_items_enable_delete_for_removable_selected_track() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("multi-track");
        let removable_track_id = sequence.add_video_track();
        state.test_set_sequence(Some(sequence));
        state.selection.selected_track_ids = vec![removable_track_id];

        let menu_items = default_menu_items_for_app_state(&state);

        assert!(app_state_action_enabled(&Action::DeleteSelection, &state));
        assert!(app_state_action_enabled(
            &Action::RippleDeleteSelection,
            &state
        ));
        assert!(menu_item(&menu_items, "编辑", "删除所选").enabled);
    }

    #[test]
    fn app_state_menu_items_enable_paste_after_copying_clip() {
        let mut state = state_with_selected_clip();
        state.copy_selected_clips_to_clipboard().expect("copy clip");

        let menu_items = default_menu_items_for_app_state(&state);

        assert!(state.can_paste_from_app_clipboard());
        assert!(menu_item(&menu_items, "编辑", "粘贴").enabled);

        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;
        let menu_items = default_menu_items_for_app_state(&state);

        assert!(!state.can_paste_from_app_clipboard());
        assert!(!menu_item(&menu_items, "编辑", "粘贴").enabled);
    }

    #[test]
    fn app_state_menu_items_disable_animation_paste_for_locked_target_track() {
        let mut state = state_with_selected_clip();
        let selection = state.primary_selected_clip().expect("selected clip");
        let tb = state.active_sequence().expect("sequence").time_base();
        let key_time = tt(12, tb);
        state
            .mutate_clip_property(
                selection,
                PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.to_owned(),
                    keyframe: Keyframe::linear(key_time, PropertyValue::Float(0.5)),
                },
                "seed opacity keyframe",
            )
            .expect("seed keyframe");
        let (property, keyframe_id) = state
            .clip_snapshot(selection)
            .and_then(|clip| clip.property_bag().ok())
            .and_then(|bag| {
                let property = bag.address_for_path(Transform2D::OPACITY_PATH)?;
                let keyframe_id = bag.property_by_address(&property)?.1.keyframe_at(key_time)?.id;
                Some((property, keyframe_id))
            })
            .expect("opacity key identity");
        state.set_animation_keyframe_selection(vec![crate::app::AnimationKeyframeSelection {
            property: crate::app::AnimationPropertySelection {
                owner: crate::app::AnimationOwner::Clip(selection.clip_id),
                property,
            },
            keyframe_id,
        }]);
        assert!(state.copy_selected_animation_keyframes(selection).expect("copy keyframe"));

        let menu_items = default_menu_items_for_app_state(&state);
        assert!(state.can_paste_from_app_clipboard());
        assert!(menu_item(&menu_items, "编辑", "粘贴").enabled);

        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;
        let menu_items = default_menu_items_for_app_state(&state);

        assert!(!state.can_paste_from_app_clipboard());
        assert!(!menu_item(&menu_items, "编辑", "粘贴").enabled);
    }

    #[test]
    fn menu_bar_direct_keyboard_navigation_respects_submenu_before_siblings() {
        let mut menu = MenuBar::default();
        menu.menus[0].set_model(
            "File",
            vec![MenuItem::submenu(
                "Import",
                vec![MenuItem::new("Media", Action::SaveProject)],
            )],
        );
        menu.layout(Rect::new(0.0, 0.0, 900.0, MENU_BAR_HEIGHT));
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );
        menu.menus[0].open_menu(&mut ctx);
        for key in [KeyCode::Right, KeyCode::Left] {
            assert_eq!(
                menu.event(
                    &UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                    &mut ctx
                ),
                EventResult::Handled
            );
            assert_eq!(
                menu.open_menu_index(),
                Some(0),
                "entering/leaving a submenu cannot switch the root menu"
            );
        }
        assert_eq!(
            menu.event(
                &UiEvent::KeyDown { key: KeyCode::Left, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Handled
        );
        assert_eq!(menu.open_menu_index(), Some(menu.menus.len() - 1));
        assert!(actions.borrow().is_empty());
        assert!(ctx.requests.menu_command.is_none());
    }

    #[test]
    fn menu_bar_switches_open_menu_on_trigger_click() {
        let mut menu = MenuBar::default();
        menu.layout(Rect::new(0.0, 0.0, 720.0, MENU_BAR_HEIGHT));
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = {
            let dispatched = Rc::clone(&dispatched);
            move |action| dispatched.borrow_mut().push(action)
        };
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        let file_trigger = trigger_point(&menu, 0);
        let help_trigger = trigger_point(&menu, menu.child_count() - 1);

        click_menu(&mut menu, &mut ctx, file_trigger);
        click_menu(&mut menu, &mut ctx, help_trigger);
        assert_eq!(press_enter(&mut menu, &mut ctx), EventResult::Handled);

        assert!(
            dispatched.borrow().is_empty(),
            "router confirms the editor before dispatch"
        );
        let Some(mondrian_ui_core::widget::MenuCommand::Action(action)) =
            ctx.requests.menu_command.as_ref()
        else {
            panic!("expected a confirmed menu action request");
        };
        match action {
            Action::Custom { namespace, name, .. } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_ABOUT);
            }
            other => panic!("expected about action after menu switch, got {other:?}"),
        }
    }

    #[test]
    fn menu_bar_reports_open_dropdown_overlay() {
        let mut menu = MenuBar::default();
        menu.layout(Rect::new(0.0, 0.0, 720.0, MENU_BAR_HEIGHT));
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = {
            let dispatched = Rc::clone(&dispatched);
            move |action| dispatched.borrow_mut().push(action)
        };
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        let file_trigger = trigger_point(&menu, 0);
        click_menu(&mut menu, &mut ctx, file_trigger);

        assert!(menu.overlay_hit_test(Point::new(8.0, MENU_BAR_HEIGHT + 8.0)));
    }

    #[test]
    fn menu_bar_trigger_hit_test_excludes_unused_allocation() {
        let mut menu = MenuBar::default();
        menu.layout(Rect::new(100.0, 0.0, 500.0, MENU_BAR_HEIGHT));

        assert!(menu.trigger_hit_test(Point::new(116.0, 10.0)));
        assert!(!menu.trigger_hit_test(Point::new(594.0, 10.0)));
    }

    #[test]
    fn menu_bar_switches_open_menu_on_trigger_hover() {
        let mut menu = MenuBar::default();
        menu.layout(Rect::new(0.0, 0.0, 720.0, MENU_BAR_HEIGHT));
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let dispatch = {
            let dispatched = Rc::clone(&dispatched);
            move |action| dispatched.borrow_mut().push(action)
        };
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        let file_trigger = trigger_point(&menu, 0);
        let help_trigger = trigger_point(&menu, menu.child_count() - 1);

        click_menu(&mut menu, &mut ctx, file_trigger);

        assert_eq!(
            menu.event(
                &UiEvent::MouseMove {
                    position: help_trigger,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(press_enter(&mut menu, &mut ctx), EventResult::Handled);

        assert!(
            dispatched.borrow().is_empty(),
            "router confirms the editor before dispatch"
        );
        let Some(mondrian_ui_core::widget::MenuCommand::Action(action)) =
            ctx.requests.menu_command.as_ref()
        else {
            panic!("expected a confirmed menu action request");
        };
        match action {
            Action::Custom { namespace, name, .. } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_ABOUT);
            }
            other => panic!("expected about action after hover menu switch, got {other:?}"),
        }
    }

    #[test]
    fn default_menu_items_use_stable_app_shell_about_action() {
        let menu_items = default_menu_items();
        let help_items = menu_items
            .iter()
            .find_map(|(label, items)| (*label == "帮助").then_some(items))
            .expect("help menu");
        let about = help_items.iter().find(|item| item.label == "关于").expect("about item");

        match about.action().expect("about action") {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, APP_SHELL_ABOUT);
                assert!(payload.is_null());
            }
            other => panic!("expected app-shell about action, got {other:?}"),
        }
    }

    #[test]
    fn default_menu_items_use_stable_app_shell_preferences_action() {
        let menu_items = default_menu_items();
        let preferences = menu_item(&menu_items, "编辑", "偏好设置...");

        match preferences.action().expect("preferences action") {
            Action::Custom { namespace, name, payload } => {
                assert_eq!(namespace, APP_SHELL_NAMESPACE);
                assert_eq!(name, crate::app::ui_actions::APP_SHELL_PREFERENCES);
                assert!(payload.is_null());
            }
            other => panic!("expected app-shell preferences action, got {other:?}"),
        }
    }

    #[test]
    fn default_menu_items_include_close_project() {
        let menu_items = default_menu_items();
        let file_items = menu_items
            .iter()
            .find_map(|(label, items)| (*label == "文件").then_some(items))
            .expect("file menu");
        let close_project = file_items
            .iter()
            .find(|item| item.label == "关闭项目")
            .expect("close project item");

        assert_eq!(close_project.action(), Some(&Action::CloseProject));
    }

    #[test]
    fn default_menu_items_expose_view_fullscreen_command() {
        let menu_items = default_menu_items();
        let view_items = menu_items
            .iter()
            .find_map(|(label, items)| (*label == "视图").then_some(items))
            .expect("view menu");
        let fullscreen = view_items
            .iter()
            .find(|item| item.label == "切换全屏")
            .expect("fullscreen item");

        assert_eq!(fullscreen.action(), Some(&Action::ToggleFullscreen));
    }
}
