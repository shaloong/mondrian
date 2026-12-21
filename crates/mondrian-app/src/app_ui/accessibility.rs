//! Native accessibility adapter for the existing Widget tree and event router.

use accesskit::{
    Action as AxAction, Affine, Node, NodeId, Rect as AxRect, Role, TreeId, TreeInfo, TreeUpdate,
};
use accesskit_winit::{Adapter, Event as AxEvent};
use mondrian_editor_state::Action;
use mondrian_ui_core::tree::WidgetTreeView;
use mondrian_ui_core::types::{
    EventResult, KeyCode, Modifiers, MouseButton, Rect, UiEvent, WidgetId,
};
use mondrian_ui_core::widget::{AccessibilityRole, AccessibilityText, AccessibilityValue};
use mondrian_ui_core::{Widget, WidgetTree};
use mondrian_ui_events::EventRouter;
use std::collections::{HashMap, HashSet};
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::window::Window;

use super::runtime::WinitUiRuntime;

const ROOT: NodeId = NodeId(0);

#[derive(Default)]
struct SemanticTree {
    ids: HashMap<WidgetId, NodeId>,
    widgets: HashMap<NodeId, WidgetId>,
    virtual_ids: HashMap<(WidgetId, u64), NodeId>,
    virtual_targets: HashMap<NodeId, (WidgetId, u64)>,
    text_ids: HashMap<(WidgetId, usize), NodeId>,
    next_id: u64,
}

impl SemanticTree {
    fn id_for(&mut self, widget: WidgetId) -> NodeId {
        *self.ids.entry(widget).or_insert_with(|| {
            self.next_id += 1;
            NodeId(self.next_id)
        })
    }

    fn id_for_virtual(&mut self, key: (WidgetId, u64)) -> NodeId {
        *self.virtual_ids.entry(key).or_insert_with(|| {
            self.next_id += 1;
            NodeId(self.next_id)
        })
    }

    fn id_for_text(&mut self, widget: WidgetId, run: usize) -> NodeId {
        *self.text_ids.entry((widget, run)).or_insert_with(|| {
            self.next_id += 1;
            NodeId(self.next_id)
        })
    }

    fn snapshot(
        &mut self,
        root: &dyn Widget,
        focused: Option<WidgetId>,
        bounds: Rect,
        scale: f64,
    ) -> TreeUpdate {
        let mut nodes = Vec::new();
        let mut present = HashSet::new();
        let mut present_virtual = HashSet::new();
        let mut present_text = HashSet::new();
        let children = self.visit(
            root,
            bounds,
            &mut nodes,
            &mut present,
            &mut present_virtual,
            &mut present_text,
        );
        self.ids.retain(|widget, _| present.contains(widget));
        self.widgets.retain(|_, widget| present.contains(widget));
        self.virtual_ids.retain(|key, _| present_virtual.contains(key));
        self.virtual_targets.retain(|_, key| present_virtual.contains(key));
        self.text_ids.retain(|key, _| present_text.contains(key));

        let mut window = Node::new(Role::Window);
        window.set_label("Mondrian");
        window.set_bounds(ax_rect(bounds));
        window.set_transform(Affine::scale(scale));
        window.set_children(children);
        nodes.push((ROOT, window));

        TreeUpdate {
            focus: focused.and_then(|widget| self.ids.get(&widget).copied()).unwrap_or(ROOT),
            nodes,
            tree: Some(TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
        }
    }

    fn visit(
        &mut self,
        widget: &dyn Widget,
        clip: Rect,
        nodes: &mut Vec<(NodeId, Node)>,
        present: &mut HashSet<WidgetId>,
        present_virtual: &mut HashSet<(WidgetId, u64)>,
        present_text: &mut HashSet<(WidgetId, usize)>,
    ) -> Vec<NodeId> {
        let semantic = widget.accessibility();
        let visible_bounds = widget.accessibility_bounds().map(|bounds| bounds.intersection(&clip));
        if visible_bounds.is_some_and(|bounds| bounds.width <= 0.0 || bounds.height <= 0.0) {
            return Vec::new();
        }

        let child_clip = widget
            .child_hit_test_clip()
            .map(|child_clip| clip.intersection(&child_clip))
            .unwrap_or(clip);
        let mut children = Vec::new();
        for index in 0..widget.child_count() {
            if let Some(child) = widget.child(index) {
                children.extend(self.visit(
                    child,
                    child_clip,
                    nodes,
                    present,
                    present_virtual,
                    present_text,
                ));
            }
        }

        for region in widget.accessibility_virtual_children() {
            let bounds = region.bounds.intersection(&clip);
            if bounds.width <= 0.0 || bounds.height <= 0.0 {
                continue;
            }
            let key = (widget.id(), region.key);
            let id = self.id_for_virtual(key);
            present_virtual.insert(key);
            self.virtual_targets.insert(id, key);
            let mut node = Node::new(role(region.role));
            node.set_label(region.name);
            node.set_bounds(ax_rect(bounds));
            if region.enabled {
                node.add_action(AxAction::Click);
            } else {
                node.set_disabled();
            }
            nodes.push((id, node));
            children.push(id);
        }

        let Some(semantic) = semantic else {
            return children;
        };
        let id = self.id_for(semantic.widget_id);
        present.insert(semantic.widget_id);
        self.widgets.insert(id, semantic.widget_id);
        let mut node = Node::new(role(semantic.role));
        if let Some(name) = semantic.name {
            // AccessKit exposes the text of a static Label through its value,
            // including the accessible name computed by UIA and AT-SPI.
            if semantic.role == AccessibilityRole::Label {
                node.set_value(name);
            } else {
                node.set_label(name);
            }
        }
        if let Some(bounds) = visible_bounds {
            node.set_bounds(ax_rect(bounds));
        }
        if widget.child_hit_test_clip().is_some() {
            node.set_clips_children();
        }
        if semantic.state.disabled {
            node.set_disabled();
        }
        if semantic.state.read_only {
            node.set_read_only();
        }
        if semantic.role == AccessibilityRole::Checkbox
            && let Some(checked) = semantic.state.checked
        {
            node.set_toggled(checked.into());
        }
        if let Some(expanded) = semantic.state.expanded {
            node.set_expanded(expanded);
        }
        if let Some(selected) = semantic.state.selected {
            node.set_selected(selected);
        }
        if semantic.state.focusable && !semantic.state.disabled {
            node.add_action(AxAction::Focus);
            if matches!(
                semantic.role,
                AccessibilityRole::Button | AccessibilityRole::Checkbox | AccessibilityRole::Menu
            ) {
                node.add_action(AxAction::Click);
            }
            if matches!(
                semantic.role,
                AccessibilityRole::TextInput
                    | AccessibilityRole::MultilineTextInput
                    | AccessibilityRole::Slider
            ) && !semantic.state.read_only
            {
                node.add_action(AxAction::SetValue);
            }
        }
        if let Some(value) = semantic.value {
            super::accessibility_value::apply_value(&mut node, semantic.role, value);
        }
        if let Some(text) = widget.accessibility_text() {
            let run_ids: Vec<_> = (0..text.runs.len())
                .map(|index| {
                    present_text.insert((semantic.widget_id, index));
                    self.id_for_text(semantic.widget_id, index)
                })
                .collect();
            let mut previous_on_line = None;
            for (index, run) in text.runs.into_iter().enumerate() {
                let run_id = run_ids[index];
                let mut text_node = Node::new(Role::TextRun);
                text_node.set_value(run.text);
                text_node.set_character_lengths(run.character_lengths);
                text_node.set_word_starts(run.word_starts);
                if let Some(previous) = previous_on_line {
                    text_node.set_previous_on_line(previous);
                }
                previous_on_line = None;
                if run.continues_line
                    && let Some(&next) = run_ids.get(index + 1)
                {
                    text_node.set_next_on_line(next);
                    previous_on_line = Some(run_id);
                }
                nodes.push((run_id, text_node));
            }
            if let (Some(&anchor), Some(&focus)) =
                (run_ids.get(text.anchor.run), run_ids.get(text.focus.run))
            {
                node.set_text_selection(accesskit::TextSelection {
                    anchor: accesskit::TextPosition {
                        node: anchor,
                        character_index: text.anchor.character,
                    },
                    focus: accesskit::TextPosition {
                        node: focus,
                        character_index: text.focus.character,
                    },
                });
                if semantic.state.focusable && !semantic.state.disabled {
                    node.add_action(AxAction::SetTextSelection);
                }
            }
            children.extend(run_ids);
        }
        node.set_children(children);
        nodes.push((id, node));
        vec![id]
    }
}

fn ax_rect(bounds: Rect) -> AxRect {
    AxRect::from_origin_size(
        (f64::from(bounds.x), f64::from(bounds.y)),
        (f64::from(bounds.width), f64::from(bounds.height)),
    )
}

fn role(role: AccessibilityRole) -> Role {
    match role {
        AccessibilityRole::Label => Role::Label,
        AccessibilityRole::Button => Role::Button,
        AccessibilityRole::Checkbox => Role::CheckBox,
        AccessibilityRole::Slider => Role::Slider,
        AccessibilityRole::TextInput => Role::TextInput,
        AccessibilityRole::MultilineTextInput => Role::MultilineTextInput,
        AccessibilityRole::Menu => Role::Menu,
        AccessibilityRole::MenuItem => Role::MenuItem,
        AccessibilityRole::ScrollView => Role::ScrollView,
        AccessibilityRole::Splitter => Role::Splitter,
        AccessibilityRole::Timeline => Role::Group,
        AccessibilityRole::Grid => Role::Grid,
        AccessibilityRole::Canvas => Role::Canvas,
        AccessibilityRole::ColorPicker => Role::ColorWell,
        AccessibilityRole::Group => Role::Group,
    }
}

/// One adapter and node identity map per native window generation.
pub struct WindowAccessibility {
    adapter: Adapter,
    semantics: SemanticTree,
    last_nodes: HashMap<NodeId, Node>,
    initialized: bool,
}

impl WindowAccessibility {
    pub fn new<E: From<AxEvent> + Send + 'static>(
        event_loop: &ActiveEventLoop,
        window: &Window,
        proxy: EventLoopProxy<E>,
    ) -> Self {
        let adapter = Adapter::with_event_loop_proxy(event_loop, window, proxy);
        Self {
            adapter,
            semantics: SemanticTree::default(),
            last_nodes: HashMap::new(),
            initialized: false,
        }
    }

    pub fn process_event(&mut self, window: &Window, event: &winit::event::WindowEvent) {
        self.adapter.process_event(window, event);
    }

    pub fn note_user_event(&mut self, event: &accesskit_winit::WindowEvent) {
        if matches!(
            event,
            accesskit_winit::WindowEvent::InitialTreeRequested
                | accesskit_winit::WindowEvent::AccessibilityDeactivated
        ) {
            self.initialized = false;
            self.last_nodes.clear();
        }
    }

    pub fn update(
        &mut self,
        window: &Window,
        root: &dyn Widget,
        focused: Option<WidgetId>,
        bounds: Rect,
    ) {
        self.adapter.update_if_active(|| {
            let full = self.semantics.snapshot(root, focused, bounds, window.scale_factor());
            let nodes = if self.initialized {
                full.nodes
                    .iter()
                    .filter(|(id, node)| self.last_nodes.get(id) != Some(node))
                    .cloned()
                    .collect()
            } else {
                full.nodes.clone()
            };
            self.last_nodes = full.nodes.into_iter().collect();
            let tree = (!self.initialized).then(|| TreeInfo::new(ROOT));
            self.initialized = true;
            TreeUpdate {
                nodes,
                tree,
                tree_id: TreeId::ROOT,
                focus: full.focus,
            }
        });
    }

    /// Resolve only the text range last published for this exact Widget.
    /// A stale assistive action must not land on a later draft that happens
    /// to have the same number of characters.
    fn selection_bytes(
        &self,
        widget: WidgetId,
        text: &AccessibilityText,
        requested: &accesskit::TextSelection,
    ) -> Option<(usize, usize)> {
        if self.semantics.text_ids.keys().filter(|(id, _)| *id == widget).count() != text.runs.len()
        {
            return None;
        }
        let mut result = [None, None];
        let mut start = 0;
        for (index, run) in text.runs.iter().enumerate() {
            let id = self.semantics.text_ids.get(&(widget, index))?;
            let published = self.last_nodes.get(id)?;
            if published.value() != Some(run.text.as_str())
                || published.character_lengths() != run.character_lengths.as_slice()
            {
                return None;
            }
            for (byte, position) in result.iter_mut().zip([requested.anchor, requested.focus]) {
                if position.node == *id {
                    let local = run
                        .character_lengths
                        .get(..position.character_index)?
                        .iter()
                        .map(|&length| usize::from(length))
                        .sum::<usize>();
                    *byte = Some(start + local);
                }
            }
            start += run.text.len();
        }
        Some((result[0]?, result[1]?))
    }

    pub fn route_action(
        &self,
        request: &accesskit::ActionRequest,
        window: &Window,
        root: &mut dyn Widget,
        router: &mut EventRouter,
        runtime: &mut WinitUiRuntime,
        dispatch: &dyn Fn(Action),
    ) -> bool {
        if let Some(&(parent_id, key)) = self.semantics.virtual_targets.get(&request.target_node) {
            if request.action != AxAction::Click {
                return false;
            }
            let region = {
                let tree = WidgetTreeView::new(root);
                let Some(parent) = tree.get(parent_id) else {
                    return false;
                };
                let Some(region) = parent
                    .accessibility_virtual_children()
                    .into_iter()
                    .find(|region| region.key == key && region.enabled)
                else {
                    return false;
                };
                if !parent.hit_test(region.bounds.center())
                    && !parent.overlay_hit_test(region.bounds.center())
                {
                    return false;
                }
                region
            };
            let position = region.bounds.center();
            runtime.route_window_event(
                window,
                router,
                root,
                UiEvent::MouseMove { position, modifiers: Modifiers::none() },
                dispatch,
            );
            let down = runtime.route_window_event(
                window,
                router,
                root,
                UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                dispatch,
            );
            let up = runtime.route_window_event(
                window,
                router,
                root,
                UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                dispatch,
            );
            return down == EventResult::Handled && up == EventResult::Handled;
        }
        let Some(&widget_id) = self.semantics.widgets.get(&request.target_node) else {
            return false;
        };
        let Some(semantic) =
            WidgetTreeView::new(root).get(widget_id).and_then(Widget::accessibility)
        else {
            return false;
        };
        if !semantic.state.focusable || semantic.state.disabled {
            return false;
        }
        if semantic.state.read_only && request.action == AxAction::SetValue {
            return false;
        }
        if !matches!(
            request.action,
            AxAction::Focus | AxAction::Click | AxAction::SetValue | AxAction::SetTextSelection
        ) {
            return false;
        }
        if request.action == AxAction::Click
            && !matches!(
                semantic.role,
                AccessibilityRole::Button | AccessibilityRole::Checkbox | AccessibilityRole::Menu
            )
        {
            return false;
        }
        if request.action == AxAction::SetValue
            && !matches!(
                semantic.role,
                AccessibilityRole::TextInput
                    | AccessibilityRole::MultilineTextInput
                    | AccessibilityRole::Slider
            )
        {
            return false;
        }
        if request.action == AxAction::SetValue {
            match (&semantic.role, &semantic.value, &request.data) {
                (
                    AccessibilityRole::Slider,
                    Some(AccessibilityValue::Number { min, max, .. }),
                    Some(accesskit::ActionData::NumericValue(value)),
                ) if value.is_finite() && *value >= *min && *value <= *max => {}
                (
                    AccessibilityRole::TextInput | AccessibilityRole::MultilineTextInput,
                    _,
                    Some(accesskit::ActionData::Value(_)),
                ) => {}
                _ => return false,
            }
        }
        let (selection, text_len) = {
            let tree = WidgetTreeView::new(root);
            let text = tree.get(widget_id).and_then(Widget::accessibility_text);
            let selection = if request.action == AxAction::SetTextSelection {
                let Some(accesskit::ActionData::SetTextSelection(requested)) = &request.data else {
                    return false;
                };
                let Some(bytes) =
                    text.as_ref().and_then(|text| self.selection_bytes(widget_id, text, requested))
                else {
                    return false;
                };
                Some(bytes)
            } else {
                None
            };
            let text_len = match &semantic.value {
                Some(AccessibilityValue::Text(value)) => Some(value.len()),
                _ => None,
            };
            (selection, text_len)
        };
        if !runtime.focus_native_widget(window, router, root, widget_id, dispatch) {
            return false;
        }
        match request.action {
            AxAction::Focus => {}
            AxAction::Click => {
                for event in [
                    UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                    UiEvent::KeyUp { key: KeyCode::Enter, modifiers: Modifiers::none() },
                ] {
                    runtime.route_window_event(window, router, root, event, dispatch);
                }
            }
            AxAction::SetTextSelection => {
                let Some((anchor, focus)) = selection else {
                    return false;
                };
                return runtime.route_window_event(
                    window,
                    router,
                    root,
                    UiEvent::SetTextSelection { anchor, focus },
                    dispatch,
                ) == EventResult::Handled;
            }
            AxAction::SetValue => {
                if semantic.role == AccessibilityRole::Slider {
                    let Some(accesskit::ActionData::NumericValue(value)) = &request.data else {
                        return false;
                    };
                    if !value.is_finite() || *value < f32::MIN as f64 || *value > f32::MAX as f64 {
                        return false;
                    }
                    return runtime.route_window_event(
                        window,
                        router,
                        root,
                        UiEvent::SetNumericValue(*value as f32),
                        dispatch,
                    ) == EventResult::Handled;
                }
                let Some(accesskit::ActionData::Value(value)) = &request.data else {
                    return false;
                };
                if let Some(len) = text_len {
                    if runtime.route_window_event(
                        window,
                        router,
                        root,
                        UiEvent::SetTextSelection { anchor: 0, focus: len },
                        dispatch,
                    ) != EventResult::Handled
                    {
                        return false;
                    }
                } else {
                    runtime.route_window_event(
                        window,
                        router,
                        root,
                        UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::primary() },
                        dispatch,
                    );
                }
                let event = if value.is_empty() {
                    UiEvent::KeyDown {
                        key: KeyCode::Backspace,
                        modifiers: Modifiers::none(),
                    }
                } else {
                    UiEvent::TextInput(value.to_string())
                };
                return runtime.route_window_event(window, router, root, event, dispatch)
                    == EventResult::Handled;
            }
            _ => unreachable!(),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_ui_widgets::button::Button;

    #[test]
    fn native_tree_keeps_logical_bounds_and_scales_once_at_window_root() {
        let mut button = Button::new("Play");
        let widget_id = button.id();
        button.layout(Rect::new(10.0, 20.0, 100.0, 30.0));
        let mut semantics = SemanticTree::default();
        let window_bounds = Rect::new(0.0, 0.0, 300.0, 200.0);

        let initial = semantics.snapshot(&button, None, window_bounds, 2.0);
        let native_id = semantics.ids[&widget_id];
        let window = initial.nodes.iter().find(|(id, _)| *id == ROOT).unwrap().1.clone();
        let control = initial.nodes.iter().find(|(id, _)| *id == native_id).unwrap().1.clone();
        assert_eq!(window.transform(), Some(&Affine::scale(2.0)));
        assert_eq!(window.children(), &[native_id]);
        assert_eq!(control.role(), Role::Button);
        assert_eq!(
            control.bounds(),
            Some(ax_rect(Rect::new(10.0, 20.0, 100.0, 30.0)))
        );

        let focused = semantics.snapshot(&button, Some(widget_id), window_bounds, 2.0);
        assert_eq!(focused.focus, native_id);
        assert_eq!(semantics.ids[&widget_id], native_id);
    }

    #[test]
    fn native_static_label_keeps_readable_text_across_adapters() {
        use mondrian_ui_widgets::label::Label;

        let mut label = Label::new("镜头🙂\nReady");
        let bounds = Rect::new(0., 0., 280., 80.);
        label.layout(bounds);
        let mut tree = SemanticTree::default();
        let snapshot = tree.snapshot(&label, None, bounds, 1.0);
        let id = tree.ids[&label.id()];
        let node = &snapshot.nodes.iter().find(|(key, _)| *key == id).unwrap().1;
        assert_eq!(node.role(), Role::Label);
        assert_eq!(node.value(), Some("镜头🙂\nReady"));
        assert!(!node.supports_action(AxAction::Focus));
        assert!(!node.supports_action(AxAction::SetValue));

        label.set_text("Updated".to_owned());
        let snapshot = tree.snapshot(&label, None, bounds, 1.0);
        let node = &snapshot.nodes.iter().find(|(key, _)| *key == id).unwrap().1;
        assert_eq!(node.value(), Some("Updated"));
    }

    #[test]
    fn native_text_ranges_preserve_graphemes_and_current_caret() {
        use mondrian_ui_widgets::MultilineTextInput;
        let value = "镜头🙂\nA";
        let mut widget = MultilineTextInput::new("Notes").with_text(value);
        let bounds = Rect::new(0., 0., 300., 100.);
        widget.layout(bounds);
        let mut tree = SemanticTree::default();
        let snapshot = tree.snapshot(&widget, Some(widget.id()), bounds, 1.0);
        let node_by_id = |id| &snapshot.nodes.iter().find(|(key, _)| *key == id).unwrap().1;
        let node = node_by_id(tree.ids[&widget.id()]);
        let runs: Vec<_> = node.children().iter().map(|&id| node_by_id(id)).collect();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].role(), Role::TextRun);
        assert_eq!(runs[0].value(), Some("镜头🙂\n"));
        assert_eq!(runs[0].character_lengths(), [3, 3, 4, 1]);
        assert_eq!(runs[1].value(), Some("A"));
        let selection = node.text_selection().unwrap();
        assert_eq!(selection.anchor, selection.focus);
        assert_eq!(selection.focus.node, node.children()[1]);
        assert_eq!(selection.focus.character_index, 1);
        assert!(node.supports_action(AxAction::SetTextSelection));
    }

    #[test]
    fn native_long_text_links_runs_without_splitting_words() {
        use mondrian_ui_widgets::TextInput;
        let text = "a ".repeat(200);
        let mut widget = TextInput::new("Label").with_text(text.clone());
        let bounds = Rect::new(0., 0., 300., 40.);
        widget.layout(bounds);
        let mut tree = SemanticTree::default();
        let snapshot = tree.snapshot(&widget, Some(widget.id()), bounds, 1.0);
        let node_by_id = |id| &snapshot.nodes.iter().find(|(key, _)| *key == id).unwrap().1;
        let node = node_by_id(tree.ids[&widget.id()]);
        let ids = node.children();
        assert_eq!(ids.len(), 2);
        let first = node_by_id(ids[0]);
        let second = node_by_id(ids[1]);
        assert_eq!(first.next_on_line(), Some(ids[1]));
        assert_eq!(second.previous_on_line(), Some(ids[0]));
        assert_eq!(first.character_lengths().len(), 255);
        assert_eq!(second.word_starts().first(), Some(&1));
        assert_eq!(
            format!("{}{}", first.value().unwrap(), second.value().unwrap()),
            text
        );
        assert_eq!(node.text_selection().unwrap().focus.node, ids[1]);
    }

    #[test]
    fn native_oversize_grapheme_keeps_the_exact_semantic_value() {
        let text = format!("a{}", "\u{0301}".repeat(140));
        let mut widget = mondrian_ui_widgets::TextInput::new("Label").with_text(text.clone());
        let bounds = Rect::new(0., 0., 300., 40.);
        widget.layout(bounds);
        let mut tree = SemanticTree::default();
        let snapshot = tree.snapshot(&widget, Some(widget.id()), bounds, 1.0);
        let id = tree.ids[&widget.id()];
        let node = &snapshot.nodes.iter().find(|(key, _)| *key == id).unwrap().1;
        assert_eq!(node.value(), Some(text.as_str()));
        assert!(node.children().is_empty());
        assert!(node.supports_action(AxAction::SetValue));
        assert!(!node.supports_action(AxAction::SetTextSelection));
    }

    #[test]
    fn native_integer_input_keeps_exact_value_and_existing_edit_action() {
        use mondrian_ui_widgets::number_input::NumberInput;

        let exact = (1_i64 << f64::MANTISSA_DIGITS) + 1;
        let mut input = NumberInput::new(exact, i64::MIN, i64::MAX);
        let widget_id = input.id();
        let bounds = Rect::new(0.0, 0.0, 200.0, 40.0);
        input.layout(bounds);
        let mut semantics = SemanticTree::default();
        let snapshot = semantics.snapshot(&input, Some(widget_id), bounds, 1.0);
        let native_id = semantics.ids[&widget_id];
        let node = &snapshot.nodes.iter().find(|(id, _)| *id == native_id).unwrap().1;

        assert_eq!(node.role(), Role::TextInput);
        assert_eq!(node.value().unwrap().parse::<i64>().unwrap(), exact);
        assert_eq!(node.numeric_value(), None);
        assert!(node.supports_action(AxAction::SetValue));
        assert_eq!(snapshot.focus, native_id);
        assert_eq!(input.committed_value(), exact);
    }
}
