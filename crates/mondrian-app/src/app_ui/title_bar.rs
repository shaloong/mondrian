//! App UI top chrome combining product menus, title, and window controls.
//!
//! Native window effects stay behind app-shell actions. This widget only owns
//! layout, hit testing, and drawing for the custom title/menu row.

use std::sync::OnceLock;

use super::localization::{AppUiLocale, Localizer};
use super::workspace_catalog::NamedWorkspaceCatalog;
use super::workspace_dialog::{self, workspace_action};
use mondrian_editor_state::state::WorkspacePreset;
use mondrian_editor_state::Action;
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_widgets::{elide_text_to_width, Dropdown, MenuItem, RasterImage};

use crate::app::ui_actions::app_shell_window_drag_action;
use crate::app_ui::menu_bar::{MenuBar, MENU_BAR_HEIGHT};
#[cfg(test)]
use crate::app_ui::window_controls::PlatformWindowControlStyle;
use crate::app_ui::window_controls::{WindowControl, WindowControlEdge, WindowControls};
use crate::app_ui::workspace_layout::AppUiWorkspaceLayout;

/// Height reserved for the app UI menu/title chrome.
pub const TITLE_BAR_HEIGHT: f32 = 44.0;

const BRAND_ICON_SIZE: f32 = 16.0;
const BRAND_MENU_GAP: f32 = 18.0;
const BRAND_WIDTH: f32 = BRAND_ICON_SIZE + BRAND_MENU_GAP;
const MENU_WIDTH: f32 = 500.0;
const WORKSPACE_GAP: f32 = 8.0;
const WORKSPACE_MIN_WIDTH: f32 = 64.0;

#[derive(Debug, PartialEq, Eq)]
struct WorkspaceSelectorModel {
    active: WorkspacePreset,
    choices: Vec<(WorkspacePreset, String)>,
    locale: AppUiLocale,
}

struct WorkspaceSelector {
    model: WorkspaceSelectorModel,
    dropdown: Dropdown,
}

/// Custom top chrome for product windows.
pub struct TitleBar {
    id: WidgetId,
    title: String,
    menu_bar: MenuBar,
    workspace: Option<WorkspaceSelector>,
    bounds: Rect,
    menu_bounds: Rect,
    title_bounds: Rect,
    window_controls: WindowControls,
    hovered_control: Option<WindowControl>,
    pressed_control: Option<WindowControl>,
}

impl TitleBar {
    /// Build title chrome around an existing menu bar.
    pub fn new(title: impl Into<String>, menu_bar: MenuBar) -> Self {
        Self {
            id: WidgetId::new(),
            title: title.into(),
            menu_bar,
            workspace: None,
            bounds: Rect::ZERO,
            menu_bounds: Rect::ZERO,
            title_bounds: Rect::ZERO,
            window_controls: WindowControls::default(),
            hovered_control: None,
            pressed_control: None,
        }
    }

    /// Build title chrome with an explicit platform-control style.
    #[cfg(test)]
    pub(crate) fn new_with_window_control_style(
        title: impl Into<String>,
        menu_bar: MenuBar,
        style: PlatformWindowControlStyle,
    ) -> Self {
        let mut title_bar = Self::new(title, menu_bar);
        title_bar.window_controls = WindowControls::new(style);
        title_bar
    }

    /// Access the embedded product menu.
    #[cfg(test)]
    pub(crate) fn menu_bar(&self) -> &MenuBar {
        &self.menu_bar
    }

    /// Mutable access to the embedded product menu model.
    pub(crate) fn menu_bar_mut(&mut self) -> &mut MenuBar {
        &mut self.menu_bar
    }

    /// Update the displayed document title without replacing chrome state.
    pub(crate) fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    /// Refresh checked menu rows that reflect shell-local workspace state.
    pub(crate) fn refresh_shell_menu_checked_state(
        &mut self,
        workspace_preset: WorkspacePreset,
        workspace_layout: Option<&AppUiWorkspaceLayout>,
    ) {
        self.menu_bar.refresh_shell_checked_state(workspace_preset, workspace_layout);
    }

    pub(super) fn refresh_workspace_selector(
        &mut self,
        active: WorkspacePreset,
        has_draft: bool,
        catalog: &NamedWorkspaceCatalog,
        localizer: &Localizer,
    ) {
        let choices = WorkspacePreset::ALL
            .into_iter()
            .filter(|preset| *preset != WorkspacePreset::Custom || has_draft || active == *preset)
            .chain(catalog.iter().map(|workspace| WorkspacePreset::Named(workspace.id)))
            .map(|preset| (preset, catalog.label(preset).localized(localizer)))
            .collect();
        let model = WorkspaceSelectorModel { active, choices, locale: localizer.locale() };
        if self.workspace.as_ref().is_some_and(|selector| selector.model == model) {
            return;
        }
        let label = catalog.label(active).localized(localizer);
        let mut items = Vec::new();
        let mut named_group = false;
        for (preset, name) in &model.choices {
            if matches!(preset, WorkspacePreset::Named(_)) && !named_group {
                named_group = true;
                items.push(MenuItem::separator());
            }
            items.push(
                MenuItem::new(name, Action::SwitchWorkspace(*preset)).checked(active == *preset),
            );
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::new(
            localizer.text("workspace-new"),
            workspace_action(workspace_dialog::NEW),
        ));
        if matches!(active, WorkspacePreset::Named(_)) {
            items.push(MenuItem::new(
                localizer.text("workspace-rename"),
                workspace_action(workspace_dialog::RENAME),
            ));
            items.push(MenuItem::new(
                localizer.text("workspace-delete"),
                workspace_action(workspace_dialog::DELETE),
            ));
        }
        if let Some(selector) = &mut self.workspace {
            selector.dropdown.set_model(label, items);
            selector.model = model;
        } else {
            self.workspace = Some(WorkspaceSelector {
                model,
                dropdown: Dropdown::new(label, items)
                    .with_compact_trigger()
                    .with_max_visible_items(12),
            });
        }
        if let Some(selector) = &mut self.workspace {
            selector.dropdown.set_accessibility_name(Some(localizer.text("menu-workspace")));
        }
        if self.bounds.width > 0.0 {
            self.layout(self.bounds);
        }
    }

    /// Current titlebar bounds.
    #[cfg(test)]
    pub(crate) fn bounds(&self) -> Rect {
        self.bounds
    }

    fn control_at(&self, position: Point) -> Option<WindowControl> {
        self.window_controls.control_at(position)
    }

    #[cfg(test)]
    pub(crate) fn control_bounds(&self, control: WindowControl) -> Rect {
        self.window_controls.control_bounds(control)
    }

    #[cfg(test)]
    pub(crate) fn hovered_control(&self) -> Option<WindowControl> {
        self.hovered_control
    }

    #[cfg(test)]
    pub(crate) fn pressed_control(&self) -> Option<WindowControl> {
        self.pressed_control
    }

    fn is_drag_region(&self, position: Point) -> bool {
        self.bounds.contains(position)
            && !self.menu_bar.trigger_hit_test(position)
            && !self.workspace.as_ref().is_some_and(|selector| {
                selector.dropdown.is_enabled() && selector.dropdown.trigger_contains(position)
            })
            && self.control_at(position).is_none()
    }
}

impl Widget for TitleBar {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        constraint.constrain(Size::new(800.0, TITLE_BAR_HEIGHT))
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = Rect::new(bounds.x, bounds.y, bounds.width, TITLE_BAR_HEIGHT);
        self.window_controls.layout(self.bounds);
        let controls_width = self.window_controls.total_width().min(self.bounds.width);
        let content_left = match self.window_controls.edge() {
            WindowControlEdge::Leading => self.bounds.x + controls_width + 8.0,
            WindowControlEdge::Trailing => self.bounds.x + 12.0,
        };
        let content_right = match self.window_controls.edge() {
            WindowControlEdge::Leading => self.bounds.x + self.bounds.width - 12.0,
            WindowControlEdge::Trailing => self.window_controls.bounds().x,
        };

        let workspace_x = content_left + BRAND_WIDTH;
        let mut menu_x = workspace_x;
        if let Some(selector) = &mut self.workspace {
            let preferred = selector.dropdown.measure(LayoutConstraint::LOOSE);
            // Prioritize the menu triggers over the decorative window title.
            let room = (content_right - workspace_x - WORKSPACE_GAP - 8.0).max(0.0);
            let menus = self.menu_bar.preferred_width();
            let available = (room - menus).max(WORKSPACE_MIN_WIDTH.min((room - 96.0).max(0.0)));
            let visible = available >= WORKSPACE_MIN_WIDTH;
            if selector.dropdown.is_enabled() != visible {
                selector.dropdown.set_enabled(visible);
            }
            let workspace_width = if visible {
                (preferred.width.ceil() + 8.0).max(WORKSPACE_MIN_WIDTH).min(available)
            } else {
                0.0
            };
            let height = preferred.height.min(TITLE_BAR_HEIGHT);
            selector.dropdown.layout(Rect::new(
                workspace_x,
                self.bounds.y + (TITLE_BAR_HEIGHT - height) * 0.5,
                workspace_width,
                height,
            ));
            if visible {
                menu_x += workspace_width + WORKSPACE_GAP;
            }
        }
        let menu_width = MENU_WIDTH.min((content_right - menu_x - 8.0).max(0.0));
        let menu_y = self.bounds.y + (TITLE_BAR_HEIGHT - MENU_BAR_HEIGHT) * 0.5;
        self.menu_bounds = Rect::new(menu_x, menu_y, menu_width, MENU_BAR_HEIGHT);
        self.menu_bar.layout(self.menu_bounds);

        let title_x = (self.menu_bar.content_right() + 12.0).min(content_right);
        let title_width = (content_right - title_x - 12.0).max(0.0);
        self.title_bounds = Rect::new(title_x, self.bounds.y, title_width, TITLE_BAR_HEIGHT);
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        let workspace_open =
            self.workspace.as_ref().is_some_and(|selector| selector.dropdown.is_open());
        if workspace_open
            && let Some(selector) = &mut self.workspace
            && selector.dropdown.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        if self.menu_bar.event(event, ctx) == EventResult::Handled {
            return EventResult::Handled;
        }
        if !workspace_open
            && matches!(
                event,
                UiEvent::MouseDown { .. } | UiEvent::MouseUp { .. } | UiEvent::MouseMove { .. }
            )
            && let Some(selector) = &mut self.workspace
            && selector.dropdown.is_enabled()
            && selector.dropdown.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        match event {
            UiEvent::MouseMove { position, .. } => {
                let next = self.control_at(*position);
                if next != self.hovered_control {
                    self.hovered_control = next;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                EventResult::Ignored
            }
            UiEvent::MouseDown { position, button: MouseButton::Left, .. } => {
                if let Some(control) = self.control_at(*position) {
                    self.pressed_control = Some(control);
                    self.hovered_control = Some(control);
                    ctx.request_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if self.is_drag_region(*position) {
                    (ctx.dispatch)(app_shell_window_drag_action());
                    return EventResult::Handled;
                }
                EventResult::Ignored
            }
            UiEvent::MouseUp { position, button: MouseButton::Left, .. } => {
                if let Some(control) = self.pressed_control.take() {
                    ctx.release_pointer_capture(self.id);
                    self.hovered_control = self.control_at(*position);
                    if self.hovered_control == Some(control) {
                        (ctx.dispatch)(control.action());
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                EventResult::Ignored
            }
            UiEvent::FocusLost => {
                self.hovered_control = None;
                self.pressed_control = None;
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    }

    fn paint(&self, ctx: &mut PaintContext) {
        let colors = &ctx.theme.colors;
        ctx.encoder.draw_rect(self.bounds, colors.titlebar, 0.0);
        let border_y = self.bounds.y + self.bounds.height - 1.0;
        ctx.encoder.draw_line(
            Point::new(self.bounds.x, border_y),
            Point::new(self.bounds.x + self.bounds.width, border_y),
            1.0,
            colors.border,
        );

        if let Some(image) = title_bar_favicon_image() {
            ctx.encoder.draw_raster_image(
                &image.key,
                self.brand_icon_rect(),
                image.width,
                image.height,
                image.color_space,
                image.rgba.clone(),
                mondrian_core::Color::WHITE,
            );
        }
        self.menu_bar.paint(ctx);

        let previous_clip = ctx.clip_rect;
        ctx.clip_rect = previous_clip.intersection(&self.title_bounds);
        ctx.push_clip(self.title_bounds);
        let font_size = ctx.theme.typography.small.font_size;
        let title = elide_text_to_width(&self.title, font_size, self.title_bounds.width);
        let title_width = estimate_text_width(&title, font_size).min(self.title_bounds.width);
        let title_x = self.title_bounds.x + (self.title_bounds.width - title_width) * 0.5;
        ctx.encoder.draw_text(
            &title,
            font_size,
            Point::new(
                title_x,
                self.title_bounds.y
                    + (self.title_bounds.height - ctx.theme.typography.small.line_height).max(0.0)
                        * 0.5,
            ),
            colors.text_secondary,
        );
        ctx.pop_clip();
        ctx.clip_rect = previous_clip;

        if let Some(selector) = &self.workspace
            && selector.dropdown.is_enabled()
        {
            selector.dropdown.paint(ctx);
        }
        self.window_controls.paint(ctx, self.hovered_control, self.pressed_control);
    }

    fn paint_overlay(&self, ctx: &mut PaintContext) {
        self.menu_bar.paint_overlay(ctx);
        if let Some(selector) = &self.workspace {
            selector.dropdown.paint_overlay(ctx);
        }
    }

    fn overlay_hit_test(&self, point: Point) -> bool {
        self.menu_bar.overlay_hit_test(point)
            || self
                .workspace
                .as_ref()
                .is_some_and(|selector| selector.dropdown.overlay_hit_test(point))
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        1 + usize::from(self.workspace.is_some())
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.menu_bar),
            1 => self.workspace.as_ref().map(|selector| &selector.dropdown as &dyn Widget),
            _ => None,
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.menu_bar),
            1 => self
                .workspace
                .as_mut()
                .map(|selector| &mut selector.dropdown as &mut dyn Widget),
            _ => None,
        }
    }
}

impl TitleBar {
    fn brand_x(&self) -> f32 {
        match self.window_controls.edge() {
            WindowControlEdge::Leading => {
                self.window_controls.bounds().x + self.window_controls.bounds().width + 8.0
            }
            WindowControlEdge::Trailing => self.bounds.x + 12.0,
        }
    }

    fn brand_icon_rect(&self) -> Rect {
        Rect::new(
            self.brand_x(),
            self.bounds.y + (TITLE_BAR_HEIGHT - BRAND_ICON_SIZE) * 0.5,
            BRAND_ICON_SIZE,
            BRAND_ICON_SIZE,
        )
    }
}

fn title_bar_favicon_image() -> Option<&'static RasterImage> {
    static IMAGE: OnceLock<Option<RasterImage>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            crate::product_assets::rasterize_svg_asset(
                "titlebar.favicon",
                include_str!("../../assets/favicon.svg"),
                64,
                64,
            )
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ui_actions::app_shell_quit_action;
    use crate::app_ui::test_utils::{event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
    use mondrian_ui_core::widget::{DrawCommandEncoder, EventRequests, PointerCaptureRequest};
    use mondrian_ui_theme::ThemePreset;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Recorder {
        rects: Vec<Rect>,
        lines: usize,
        texts: Vec<String>,
        raster_images: Vec<(String, Rect, u32, u32)>,
    }

    impl DrawCommandEncoder for Recorder {
        fn push_clip(&mut self, _bounds: Rect) {}
        fn pop_clip(&mut self) {}
        fn draw_rect(&mut self, bounds: Rect, _color: mondrian_core::Color, _corner_radius: f32) {
            self.rects.push(bounds);
        }
        fn draw_line(
            &mut self,
            _start: Point,
            _end: Point,
            _width: f32,
            _color: mondrian_core::Color,
        ) {
            self.lines += 1;
        }
        fn draw_text(
            &mut self,
            text: &str,
            _font_size: f32,
            _position: Point,
            _color: mondrian_core::Color,
        ) {
            self.texts.push(text.to_owned());
        }

        fn draw_raster_image(
            &mut self,
            key: &str,
            bounds: Rect,
            width: u32,
            height: u32,
            _color_space: mondrian_ui_core::RasterImageColorSpace,
            _rgba: std::sync::Arc<[u8]>,
            _tint: mondrian_core::Color,
        ) {
            self.raster_images.push((key.to_owned(), bounds, width, height));
        }

        fn push_translate(&mut self, _offset: glam::Vec2) {}

        fn pop_transform(&mut self) {}
    }

    fn title_bar() -> TitleBar {
        let mut bar = TitleBar::new("Demo Project", MenuBar::default());
        bar.layout(Rect::new(0.0, 0.0, 1000.0, TITLE_BAR_HEIGHT));
        bar
    }

    fn title_bar_with_style(style: PlatformWindowControlStyle) -> TitleBar {
        let mut bar =
            TitleBar::new_with_window_control_style("Demo Project", MenuBar::default(), style);
        bar.layout(Rect::new(0.0, 0.0, 1000.0, TITLE_BAR_HEIGHT));
        bar
    }

    #[test]
    fn workspace_selector_sizes_localized_names_before_eliding_the_title() {
        let mut catalog = NamedWorkspaceCatalog::default();
        let leaf = |kind| {
            Box::new(AppUiWorkspaceLayout::Panel {
                kind,
                active_index: 0,
                hidden_tabs: vec![],
                tabs: vec![],
            })
        };
        let name = "纪录片剪辑 · 客户预览 4K / Sound Design";
        let id = catalog
            .create(
                name,
                AppUiWorkspaceLayout::Split {
                    direction: SplitDirection::Horizontal,
                    ratio: 0.5,
                    first: leaf(mondrian_editor_state::state::PanelKind::Viewer),
                    second: leaf(mondrian_editor_state::state::PanelKind::Timeline),
                },
            )
            .expect("workspace");
        for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn] {
            let mut bar = title_bar_with_style(PlatformWindowControlStyle::current());
            let localizer = Localizer::new(locale).expect("catalog");
            bar.refresh_workspace_selector(WorkspacePreset::Named(id), false, &catalog, &localizer);
            for width in [1440.0, 640.0, 960.0] {
                bar.layout(Rect::new(0.0, 0.0, width, TITLE_BAR_HEIGHT));
                let dropdown = &bar.workspace.as_ref().expect("selector").dropdown;
                let trigger = dropdown.accessibility_bounds().expect("trigger");
                assert_eq!(dropdown.label(), name);
                assert!(trigger.x + trigger.width <= bar.menu_bar.bounds().x);
                if width >= 960.0 {
                    assert!(trigger.width >= dropdown.measure(LayoutConstraint::LOOSE).width);
                    assert!(trigger.width > 176.0);
                }
                if matches!(bar.window_controls.edge(), WindowControlEdge::Trailing) {
                    assert!(bar.menu_bar.content_right() <= bar.window_controls.bounds().x);
                }
            }
        }
    }

    #[test]
    fn workspace_selector_owns_its_trigger_without_overlapping_chrome() {
        for style in [
            PlatformWindowControlStyle::current(),
            PlatformWindowControlStyle::MacOs,
        ] {
            let mut bar = title_bar_with_style(style);
            let catalog = NamedWorkspaceCatalog::default();
            let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
            bar.refresh_workspace_selector(WorkspacePreset::Editing, false, &catalog, &localizer);
            let selector = &bar.workspace.as_ref().unwrap().dropdown;
            let bounds = selector.accessibility_bounds().expect("selector bounds");
            let point = Point::new(
                bounds.x + bounds.width * 0.5,
                bounds.y + bounds.height * 0.5,
            );
            assert_eq!(
                selector.checked_for_action(&Action::SwitchWorkspace(WorkspacePreset::Editing)),
                Some(true)
            );
            assert!(!bar.is_drag_region(point));
            assert!(!bar.menu_bar.trigger_hit_test(point));
            assert!(bar.control_at(point).is_none());
            assert!(bounds.x + bounds.width <= bar.menu_bar().bounds().x);
            let id = selector.id();
            bar.refresh_workspace_selector(WorkspacePreset::Audio, false, &catalog, &localizer);
            let selector = &bar.workspace.as_ref().unwrap().dropdown;
            assert_eq!(selector.id(), id);
            assert_eq!(
                selector.checked_for_action(&Action::SwitchWorkspace(WorkspacePreset::Audio)),
                Some(true)
            );
            bar.layout(Rect::new(0.0, 0.0, 350.0, TITLE_BAR_HEIGHT));
            if let Some(selector) = &bar.workspace
                && selector.dropdown.is_enabled()
            {
                let bounds = selector.dropdown.accessibility_bounds().unwrap();
                assert!(bounds.x + bounds.width <= bar.menu_bar().bounds().x);
            }
        }
    }

    #[test]
    fn title_bar_lays_out_menu_and_window_controls_in_one_row() {
        let bar = title_bar();

        assert_eq!(bar.bounds(), Rect::new(0.0, 0.0, 1000.0, TITLE_BAR_HEIGHT));
        assert_eq!(
            bar.menu_bar().bounds().y,
            (TITLE_BAR_HEIGHT - MENU_BAR_HEIGHT) * 0.5
        );
        let icon_bounds = bar.brand_icon_rect();
        assert!(bar.menu_bar().bounds().x > icon_bounds.x + icon_bounds.width);
        assert_eq!(
            bar.control_bounds(WindowControl::Close).width,
            PlatformWindowControlStyle::current().button_width()
        );
        let close_x = bar.control_bounds(WindowControl::Close).x;
        match PlatformWindowControlStyle::current().edge() {
            WindowControlEdge::Leading => {
                assert!(close_x < bar.menu_bar().bounds().x);
            }
            WindowControlEdge::Trailing => {
                assert!(close_x > bar.menu_bar().bounds().x);
            }
        }
    }

    #[test]
    fn title_bar_offsets_content_for_macos_leading_window_controls() {
        let bar = title_bar_with_style(PlatformWindowControlStyle::MacOs);

        assert!(bar.control_bounds(WindowControl::Close).x < bar.menu_bar().bounds().x);
        assert!(bar.menu_bar().bounds().x >= PlatformWindowControlStyle::MacOs.total_width());
        assert!(bar.is_drag_region(Point::new(860.0, 14.0)));
    }

    #[test]
    fn title_bar_window_control_dispatches_app_shell_command_on_release() {
        let mut bar = title_bar();
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcuts = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcuts,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );
        let close = bar.control_bounds(WindowControl::Close).center();

        assert_eq!(
            bar.event(
                &UiEvent::MouseDown {
                    position: close,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Capture(bar.id()))
        );
        assert_eq!(
            bar.event(
                &UiEvent::MouseUp {
                    position: close,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(actions.borrow().as_slice(), &[app_shell_quit_action()]);
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Release(bar.id()))
        );
    }

    #[test]
    fn title_bar_drag_region_dispatches_native_drag_request() {
        let mut bar = title_bar();
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcuts = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcuts,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );

        let result = bar.event(
            &UiEvent::MouseDown {
                position: Point::new(740.0, 14.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        assert_eq!(result, EventResult::Handled);
        assert_eq!(
            actions.borrow().as_slice(),
            &[app_shell_window_drag_action()]
        );
    }

    #[test]
    fn title_bar_unused_menu_allocation_remains_draggable() {
        let bar = title_bar();
        let menu_bounds = bar.menu_bar().bounds();

        assert!(bar.is_drag_region(Point::new(
            menu_bounds.x + menu_bounds.width - 8.0,
            menu_bounds.center().y,
        )));
    }

    #[test]
    fn title_bar_title_uses_blank_space_after_actual_menu_content() {
        let bar = title_bar();
        let menu_bounds = bar.menu_bar().bounds();
        let content_right = bar.menu_bar().content_right();

        assert!(content_right < menu_bounds.x + menu_bounds.width);
        assert_eq!(bar.title_bounds.x, content_right + 12.0);
    }

    #[test]
    fn title_bar_paints_platform_window_controls() {
        let bar = title_bar();
        let mut recorder = Recorder::default();
        let theme = ThemePreset::Dark.build();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut recorder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 1000.0, 200.0),
        };

        bar.paint(&mut ctx);

        assert!(!recorder.texts.iter().any(|text| text == "Mondrian"));
        assert!(recorder.texts.iter().any(|text| text == "Demo Project"));
        match PlatformWindowControlStyle::current().edge() {
            WindowControlEdge::Leading => {
                assert!(
                    recorder.rects.len() >= 3,
                    "window controls should be painted as platform geometry"
                );
            }
            WindowControlEdge::Trailing => {
                assert!(
                    recorder.lines >= 7,
                    "window controls should be painted as platform geometry"
                );
            }
        }
    }

    #[test]
    fn title_bar_paints_favicon_before_menu_bar() {
        let bar = title_bar();
        let mut recorder = Recorder::default();
        let theme = ThemePreset::Dark.build();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut recorder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 1000.0, 200.0),
        };

        bar.paint(&mut ctx);

        let (_, icon_bounds, width, height) = recorder
            .raster_images
            .iter()
            .find(|(key, _, _, _)| key == "titlebar.favicon")
            .expect("title bar should paint the product favicon");
        assert_eq!((*width, *height), (64, 64));
        assert_eq!(*icon_bounds, bar.brand_icon_rect());
        assert!(icon_bounds.x < bar.menu_bar().bounds().x);
    }

    #[test]
    fn title_bar_favicon_asset_rasterizes() {
        let image = title_bar_favicon_image().expect("favicon.svg should rasterize");

        assert_eq!(image.key, "titlebar.favicon");
        assert_eq!((image.width, image.height), (64, 64));
        assert_eq!(image.rgba.len(), 64 * 64 * 4);
    }
}
