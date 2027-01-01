//! Short project edits keep their draft and target identity until confirmation.

use mondrian_core::types::{ClipId, SequenceId};
use mondrian_editor_state::{Action, AuthoringSessionId};
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_widgets::{Button, DialogSurface, Label, TextInput};

use super::localization::Localizer;
use crate::app::media_asset_mutation::{RelinkFacts, RelinkReview};
use crate::app::ui_actions::{
    app_shell_close_modal_action, sequence_create_named_action, sequence_delete_action,
    sequence_update_settings_action, timeline_precompose_selection_action,
    SequenceCreateNamedPayload, SequenceTargetPayload, SequenceUpdateSettingsPayload,
    TimelinePrecomposeSelectionPayload, APP_SHELL_NAMESPACE,
};
use crate::app::ui_actions::{asset_decide_relink_action, AssetRelinkDecision};
use crate::app::AppState;

pub(super) const NEW: &str = "sequence.prompt.new";
pub(super) const DUPLICATE: &str = "sequence.prompt.duplicate";
pub(super) const RENAME: &str = "sequence.prompt.rename";
pub(super) const DELETE: &str = "sequence.prompt.delete";
pub(super) const NEST: &str = "sequence.prompt.nest";
pub(super) const CONFIRM: &str = "project.prompt.confirm";

pub(super) fn action(name: &str) -> Action {
    Action::Custom {
        namespace: APP_SHELL_NAMESPACE.to_owned(),
        name: name.to_owned(),
        payload: serde_json::Value::Null,
    }
}

pub(super) fn is_command(name: &str) -> bool {
    matches!(name, NEW | DUPLICATE | RENAME | DELETE | NEST | CONFIRM)
}

pub(super) fn enabled(name: &str, state: &AppState) -> bool {
    match name {
        DELETE => state.active_sequence_id().is_some_and(|id| state.can_delete_sequence(id)),
        NEST => state.can_precompose_selection("Nest"),
        NEW | DUPLICATE | RENAME => state.active_sequence().is_some(),
        CONFIRM => true,
        _ => false,
    }
}

fn suggested_name(state: &AppState, base: String, numbered: bool) -> String {
    let taken: std::collections::HashSet<_> =
        state.sequences().iter().map(|s| s.name.as_str()).collect();
    if !numbered && !taken.contains(base.as_str()) {
        return base;
    }
    let mut number = if numbered { 1 } else { 2 };
    loop {
        let name = format!("{base} {number}");
        if !taken.contains(name.as_str()) {
            return name;
        }
        number += 1;
    }
}

pub(super) fn duplicate(state: &AppState, localizer: &Localizer) -> Option<Action> {
    let current = state.active_sequence()?;
    let base = format!(
        "{} {}",
        current.name,
        localizer.text("sequence-copy-suffix")
    );
    Some(sequence_create_named_action(SequenceCreateNamedPayload {
        name: suggested_name(state, base, false),
        duplicate_of: Some(current.id),
    }))
}

enum Edit {
    Create,
    Rename,
    Delete,
    Nest(Vec<ClipId>),
    Relink(AssetRelinkDecision),
}

/// One-field editor or scoped confirmation for a project operation.
pub struct ProjectPrompt {
    id: WidgetId,
    session: AuthoringSessionId,
    sequence: SequenceId,
    edit: Edit,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    title: Label,
    detail: Label,
    rows: Vec<(Label, Label)>,
    input: Option<TextInput>,
    cancel: Button,
    confirm: Button,
}

impl ProjectPrompt {
    pub(super) fn sequence(command: &str, state: &AppState, localizer: &Localizer) -> Option<Self> {
        let sequence = state.active_sequence()?;
        let (edit, title, confirm, value) = match command {
            NEW => (
                Edit::Create,
                "sequence-new-title",
                "sequence-create-confirm",
                Some(suggested_name(
                    state,
                    localizer.text("sequence-default-name"),
                    true,
                )),
            ),
            RENAME => (
                Edit::Rename,
                "sequence-rename-title",
                "sequence-rename-confirm",
                Some(sequence.name.clone()),
            ),
            NEST => (
                Edit::Nest(state.selected_clips().iter().map(|item| item.clip_id).collect()),
                "sequence-nest-title",
                "sequence-nest-confirm",
                Some(suggested_name(
                    state,
                    localizer.text("sequence-nest-default-name"),
                    true,
                )),
            ),
            DELETE => (
                Edit::Delete,
                "sequence-delete-title",
                "sequence-delete-confirm",
                None,
            ),
            _ => return None,
        };
        Self::new(state, localizer, edit, title, confirm, value)
    }

    fn new(
        state: &AppState,
        localizer: &Localizer,
        edit: Edit,
        title: &str,
        confirm: &str,
        value: Option<String>,
    ) -> Option<Self> {
        let sequence = state.active_sequence()?;
        let input = value.map(|value| {
            let mut input =
                TextInput::new(localizer.text("sequence-name-placeholder")).with_text(value);
            input.select_all();
            input
        });
        Some(Self {
            id: WidgetId::new(),
            session: state.authoring_session_id()?,
            sequence: sequence.id,
            edit,
            surface: DialogSurface::new(Size::new(280.0, 172.0), Size::new(400.0, 172.0))
                .with_content_padding(20.0),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title: Label::new(localizer.text(title))
                .popover_foreground()
                .with_font_size(17.0)
                .with_padding(0.0, 0.0),
            detail: Label::new(&sequence.name).muted().with_padding(0.0, 0.0).wrapped(),
            rows: Vec::new(),
            input,
            cancel: Button::new(localizer.text("sequence-cancel"))
                .secondary()
                .on_click(app_shell_close_modal_action()),
            confirm: Button::new(localizer.text(confirm)).primary().on_click(action(CONFIRM)),
        })
    }

    pub(super) fn relink(
        state: &AppState,
        review: RelinkReview,
        localizer: &Localizer,
    ) -> Option<Self> {
        let mut dialog = Self::new(
            state,
            localizer,
            Edit::Relink(review.decision),
            "relink-review-title",
            "relink-review-accept",
            None,
        )?;
        let mut row = |key: &str, value: String| {
            dialog.rows.push((
                Label::new(localizer.text(key)).muted().with_padding(0.0, 0.0),
                Label::new(value).popover_foreground().with_padding(0.0, 0.0),
            ));
        };
        let file = |path: &std::path::Path| {
            path.file_name().unwrap_or_default().to_string_lossy().into_owned()
        };
        let same_name = review.from.file_name() == review.to.file_name();
        if !same_name {
            row("relink-review-current", file(&review.from));
        }
        row(
            if same_name {
                "relink-review-current"
            } else {
                "relink-review-new"
            },
            file(&review.to),
        );
        if let Some(previous) = &review.previous {
            let next = &review.replacement;
            if previous.duration != next.duration {
                let stamp = |duration: std::time::Duration| {
                    format!(
                        "{}:{:02}.{:03}",
                        duration.as_secs() / 60,
                        duration.as_secs() % 60,
                        duration.subsec_millis()
                    )
                };
                row(
                    "relink-review-duration",
                    format!("{}  →  {}", stamp(previous.duration), stamp(next.duration)),
                );
            }
            let list = |entries: Vec<String>| {
                if entries.is_empty() {
                    "—".to_owned()
                } else {
                    entries.join(" / ")
                }
            };
            if previous.video != next.video {
                let video = |facts: &RelinkFacts| {
                    list(
                        facts
                            .video
                            .iter()
                            .map(|(w, h, r)| {
                                let rate = if r.den > 0 {
                                    format!("{:.3}", r.num as f64 / r.den as f64)
                                } else {
                                    "—".into()
                                };
                                format!(
                                    "{w}×{h} {} fps",
                                    rate.trim_end_matches('0').trim_end_matches('.')
                                )
                            })
                            .collect(),
                    )
                };
                row(
                    "asset-kind-video",
                    format!("{}  →  {}", video(previous), video(next)),
                );
            }
            if previous.audio != next.audio {
                let audio = |facts: &RelinkFacts| {
                    list(
                        facts
                            .audio
                            .iter()
                            .map(|(hz, layout)| {
                                format!(
                                    "{hz} Hz {}",
                                    super::panels::native_audio_layout_label(layout, localizer)
                                )
                            })
                            .collect(),
                    )
                };
                row(
                    "asset-kind-audio",
                    format!("{}  →  {}", audio(previous), audio(next)),
                );
            }
            if previous.size != next.size
                && previous.duration == next.duration
                && previous.video == next.video
                && previous.audio == next.audio
            {
                row(
                    "relink-review-size",
                    format!("{} B  →  {} B", previous.size, next.size),
                );
            }
        } else {
            row(
                "relink-review-duration",
                localizer.text("relink-review-unknown"),
            );
        }
        dialog.detail.set_text(String::new());
        let height = 136.0 + 26.0 * dialog.rows.len() as f32;
        dialog.surface = DialogSurface::new(Size::new(300.0, height), Size::new(500.0, height))
            .with_content_padding(20.0);
        Some(dialog)
    }

    pub(super) fn relink_decision(&self) -> Option<AssetRelinkDecision> {
        if let Edit::Relink(decision) = self.edit {
            return Some(decision);
        }
        None
    }

    pub(super) fn valid_name(&mut self) -> bool {
        if let Some(input) = self.input.as_mut()
            && input.text().trim().is_empty()
        {
            input.set_text(String::new());
            return false;
        }
        true
    }

    pub(super) fn resolve(&self, state: &AppState) -> Option<Action> {
        if let Some(decision) = self.relink_decision() {
            return (state.pending_relink_decision() == Some(decision)).then(|| {
                asset_decide_relink_action(AssetRelinkDecision { accept: true, ..decision })
            });
        }
        let current = state.active_sequence()?;
        if state.authoring_session_id() != Some(self.session) || current.id != self.sequence {
            return None;
        }
        let name = self
            .input
            .as_ref()
            .map(|input| input.text().trim().to_owned())
            .unwrap_or_default();
        match &self.edit {
            Edit::Create => Some(sequence_create_named_action(SequenceCreateNamedPayload {
                name,
                duplicate_of: None,
            })),
            Edit::Rename if name != current.name => Some(sequence_update_settings_action(
                SequenceUpdateSettingsPayload {
                    sequence_id: self.sequence,
                    name,
                    settings: current.settings.clone(),
                    scene_lights: None,
                    scene_camera: None,
                },
            )),
            Edit::Delete if state.can_delete_sequence(self.sequence) => {
                Some(sequence_delete_action(SequenceTargetPayload {
                    sequence_id: self.sequence,
                }))
            }
            Edit::Nest(ids)
                if state
                    .selected_clips()
                    .iter()
                    .map(|item| item.clip_id)
                    .eq(ids.iter().copied())
                    && state.can_precompose_selection(&name) =>
            {
                Some(timeline_precompose_selection_action(
                    TimelinePrecomposeSelectionPayload { name },
                ))
            }
            _ => None,
        }
    }
}

impl Widget for ProjectPrompt {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        constraint.constrain(self.surface.preferred_size())
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.card = self.surface.card_rect(bounds);
        let content = self.surface.content_rect(self.card);
        self.title.layout(Rect::new(content.x, content.y, content.width, 26.0));
        let form = Rect::new(content.x, content.y + 38.0, content.width, 36.0);
        if let Some(input) = &mut self.input {
            input.layout(form);
        } else {
            self.detail.layout(form);
        }
        let label_width = (content.width * 0.28).min(112.0);
        for (index, (label, value)) in self.rows.iter_mut().enumerate() {
            let y = content.y + 36.0 + index as f32 * 26.0;
            label.layout(Rect::new(content.x, y, label_width, 26.0));
            value.layout(Rect::new(
                content.x + label_width,
                y,
                content.width - label_width,
                26.0,
            ));
        }
        let button_width = ((content.width - 8.0) * 0.5).clamp(0.0, 108.0);
        let button_y = content.y + content.height - 32.0;
        let right = content.x + content.width;
        self.cancel.layout(Rect::new(
            right - 2.0 * button_width - 8.0,
            button_y,
            button_width,
            32.0,
        ));
        self.confirm.layout(Rect::new(
            right - button_width,
            button_y,
            button_width,
            32.0,
        ));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let Some(input) = &mut self.input
            && input.is_focused()
            && matches!(event, UiEvent::KeyDown { .. })
            && input.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        match event {
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers }
                if *modifiers == Modifiers::none() =>
            {
                (ctx.dispatch)(app_shell_close_modal_action());
                return EventResult::Handled;
            }
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers }
                if *modifiers == Modifiers::none() && self.input.is_some() =>
            {
                (ctx.dispatch)(action(CONFIRM));
                return EventResult::Handled;
            }
            UiEvent::MouseDown { position, .. }
                if self.surface.is_outside_card(self.card, *position) =>
            {
                return EventResult::Handled
            }
            UiEvent::MouseDown { .. } | UiEvent::MouseUp { .. } | UiEvent::MouseMove { .. } => {
                for index in 1..self.child_count() {
                    if let Some(child) = self.child_mut(index)
                        && child.event(event, ctx) == EventResult::Handled
                    {
                        return EventResult::Handled;
                    }
                }
            }
            _ => {}
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        let content = self.surface.content_rect(self.card);
        self.surface
            .paint_action_divider(self.card, content.y + content.height - 32.0, ctx);
        for index in 0..self.child_count() {
            if let Some(child) = self.child(index) {
                child.paint(ctx);
            }
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_count(&self) -> usize {
        4 + self.rows.len() * 2
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.title),
            1 => Some(self.input.as_ref().map(|v| v as &dyn Widget).unwrap_or(&self.detail)),
            2 => Some(&self.cancel),
            3 => Some(&self.confirm),
            _ => self.rows.get((index - 4) / 2).map(|(label, value)| {
                if index.is_multiple_of(2) {
                    label as &dyn Widget
                } else {
                    value as &dyn Widget
                }
            }),
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.title),
            1 => {
                Some(self.input.as_mut().map(|v| v as &mut dyn Widget).unwrap_or(&mut self.detail))
            }
            2 => Some(&mut self.cancel),
            3 => Some(&mut self.confirm),
            _ => self.rows.get_mut((index - 4) / 2).map(|(label, value)| {
                if index.is_multiple_of(2) {
                    label as &mut dyn Widget
                } else {
                    value as &mut dyn Widget
                }
            }),
        }
    }
}
