//! One editable draft of a Clip effect's named image connections.
use std::sync::Arc;

use mondrian_core::{FrameRounding, SequenceId};
use mondrian_editor_state::Action;
use mondrian_effects::{effect_definition, EffectDefinition, EffectNode};
use mondrian_timeline::{Clip, EffectImageInput, EffectImageInputSource, Sequence};
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, Widget};
use mondrian_ui_widgets::{Button, DialogSurface, Dropdown, Label, MenuItem};
use serde::{Deserialize, Serialize};

use crate::app::product_action::{
    ProductAction, VisualEffectProductAction, VisualEffectSetImageInputsPayload,
    VisualEffectTargetPayload,
};
use crate::app::ui_actions::{app_shell_close_modal_action, APP_SHELL_NAMESPACE};
use crate::app_ui::localization::{AppUiLocale, Localizer};

pub(super) const OPEN: &str = "effect_image_inputs";
pub(super) const UPDATE: &str = "effect_image_inputs_update";
pub(super) const APPLY: &str = "effect_image_inputs_apply";

pub(super) fn open_action(target: VisualEffectTargetPayload) -> Action {
    shell_action(OPEN, target)
}

pub(super) fn shell_action(name: &str, payload: impl Serialize) -> Action {
    Action::Custom {
        namespace: APP_SHELL_NAMESPACE.into(),
        name: name.into(),
        payload: serde_json::json!(payload),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum Update {
    Port(usize),
    Source {
        port: usize,
        source: Option<EffectImageInputSource>,
    },
}

pub struct EffectImageInputsDialog {
    id: WidgetId,
    target: VisualEffectTargetPayload,
    sequence: SequenceId,
    definition: Arc<EffectDefinition>,
    original: Option<Vec<EffectImageInput>>,
    draft: Vec<Option<EffectImageInputSource>>,
    active_port: usize,
    sources: Vec<(EffectImageInputSource, String)>,
    stale: bool,
    localizer: Localizer,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    title: Label,
    port_label: Label,
    source_label: Label,
    port: Dropdown,
    source: Dropdown,
    status: Label,
    cancel: Button,
    apply: Button,
}

impl EffectImageInputsDialog {
    pub(super) fn new(
        sequence: &Sequence,
        target: VisualEffectTargetPayload,
        locale: AppUiLocale,
    ) -> Option<Self> {
        let (owner, effect) = target_effect(sequence, target)?;
        let definition = effect_definition(&effect.effect_type)?;
        let declaration = definition.image_input_declaration();
        if declaration.is_empty() {
            return None;
        }
        let localizer = Localizer::new(locale).expect("bundled UI catalogs");
        let original = owner.image_inputs_for_effect(effect.id).map(<[_]>::to_vec);
        let draft: Vec<_> = declaration
            .iter()
            .map(|port| {
                original
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find(|input| input.port == port.name)
                    .map(|input| input.source)
            })
            .collect();
        let active_port = declaration
            .iter()
            .zip(&draft)
            .position(|(port, source)| !port.optional && source.is_none())
            .unwrap_or(0);

        let sources = std::iter::once((
            EffectImageInputSource::Upstream,
            localizer.text("effect-image-inputs-upstream"),
        ))
        .chain(
            sequence.effect_image_source_candidates(owner.id).map(|(track, clip)| {
                let label =
                    clip.label.clone().unwrap_or_else(|| super::panels::default_clip_label(clip));
                let frame = clip
                    .position
                    .to_frame_position(sequence.settings.frame_rate, FrameRounding::Nearest)
                    .map(|position| position.frame.to_string())
                    .unwrap_or_default();
                (
                    EffectImageInputSource::ClipImage { clip_id: clip.id },
                    format!("{} · {} · {}", track.name, label, frame),
                )
            }),
        )
        .collect();
        let mut dialog = Self {
            id: WidgetId::new(),
            target,
            sequence: sequence.id,
            definition,
            original,
            draft,
            active_port,
            sources,
            stale: false,
            surface: DialogSurface::new(Size::new(330.0, 230.0), Size::new(560.0, 260.0))
                .with_content_padding(20.0),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title: Label::new(localizer.text("effect-image-inputs-title")).popover_foreground(),
            port_label: Label::new(localizer.text("effect-image-inputs-port")),
            source_label: Label::new(localizer.text("effect-image-inputs-source")),
            port: Dropdown::new("", Vec::new()).with_max_visible_items(8),
            source: Dropdown::new("", Vec::new()).with_max_visible_items(8),
            status: Label::new("").muted(),
            cancel: Button::new(localizer.text("sequence-cancel"))
                .secondary()
                .on_click(app_shell_close_modal_action()),
            apply: Button::new(localizer.text("sequence-apply"))
                .primary()
                .on_click(shell_action(APPLY, ())),
            localizer,
        };
        dialog.refresh();
        Some(dialog)
    }

    fn bindings(&self) -> Option<Vec<EffectImageInput>> {
        if self
            .definition
            .image_input_declaration()
            .iter()
            .zip(&self.draft)
            .any(|(port, source)| !port.optional && source.is_none())
        {
            return None;
        }
        Some(
            self.definition
                .image_input_declaration()
                .iter()
                .zip(&self.draft)
                .filter_map(|(port, source)| {
                    Some(EffectImageInput { port: port.name.clone(), source: (*source)? })
                })
                .collect(),
        )
    }

    pub(super) fn update(&mut self, update: Update) {
        if self.stale {
            return;
        }
        let declaration = self.definition.image_input_declaration();
        match update {
            Update::Port(port) if port < declaration.len() => self.active_port = port,
            Update::Source { port, source } if port == self.active_port => {
                let valid = match source {
                    None => declaration[port].optional,
                    Some(source) => self.sources.iter().any(|(candidate, _)| *candidate == source),
                };
                if valid {
                    self.draft[port] = source;
                }
            }
            _ => {}
        }
        self.refresh();
    }

    pub(super) fn apply(&mut self, sequence: Option<&Sequence>) -> Option<Action> {
        let bindings = self.bindings()?;
        if self.stale || Some(bindings.as_slice()) == self.original.as_deref() {
            return None;
        }
        let current =
            sequence
                .filter(|sequence| sequence.id == self.sequence)
                .is_some_and(|sequence| {
                    let Some((owner, effect)) = target_effect(sequence, self.target) else {
                        return false;
                    };
                    if owner.image_inputs_for_effect(effect.id) != self.original.as_deref()
                        || !effect_definition(&effect.effect_type)
                            .is_some_and(|definition| Arc::ptr_eq(&definition, &self.definition))
                    {
                        return false;
                    }
                    let mut sources = bindings
                        .iter()
                        .filter_map(|input| match input.source {
                            EffectImageInputSource::Upstream => None,
                            EffectImageInputSource::ClipImage { clip_id } => Some(clip_id),
                        })
                        .collect::<std::collections::HashSet<_>>();
                    if sources.is_empty() {
                        return true;
                    }
                    sequence.effect_image_source_candidates(owner.id).any(|(_, clip)| {
                        sources.remove(&clip.id);
                        sources.is_empty()
                    })
                });
        if !current {
            self.stale = true;
            self.apply.set_enabled(false);
            self.status.set_text(self.localizer.text("effect-image-inputs-stale"));
            return None;
        }
        Some(
            ProductAction::VisualEffect(VisualEffectProductAction::SetImageInputs(
                VisualEffectSetImageInputsPayload {
                    clip_id: self.target.clip_id,
                    effect_id: self.target.effect_id,
                    inputs: Some(bindings),
                },
            ))
            .into_external_action(),
        )
    }

    fn refresh(&mut self) {
        let declaration = self.definition.image_input_declaration();
        let port_titles: Vec<_> = declaration
            .iter()
            .map(|port| {
                if port.optional {
                    port.name.clone()
                } else {
                    self.localizer.format_text("effect-image-inputs-required", "port", &port.name)
                }
            })
            .collect();
        self.port.set_model(
            port_titles[self.active_port].clone(),
            port_titles
                .into_iter()
                .enumerate()
                .map(|(port, title)| {
                    MenuItem::new(title, shell_action(UPDATE, Update::Port(port)))
                        .checked(port == self.active_port)
                })
                .collect(),
        );
        let selected = self.draft[self.active_port];
        let disconnected = self.localizer.text("effect-image-inputs-disconnected");
        let mut menu = Vec::new();
        let choice =
            |source| shell_action(UPDATE, Update::Source { port: self.active_port, source });
        if declaration[self.active_port].optional {
            menu.push(
                MenuItem::new(disconnected.clone(), choice(None)).checked(selected.is_none()),
            );
        }
        menu.extend(self.sources.iter().map(|(source, label)| {
            MenuItem::new(label.clone(), choice(Some(*source))).checked(selected == Some(*source))
        }));
        let source_label = self
            .sources
            .iter()
            .find_map(|(source, label)| (selected == Some(*source)).then_some(label.clone()))
            .unwrap_or(disconnected);
        self.source.set_model(source_label, menu);

        let proposed = self.bindings();
        self.status.set_text(if proposed.is_some() {
            String::new()
        } else {
            self.localizer.text("effect-image-inputs-incomplete")
        });
        self.apply.set_enabled(
            proposed.as_deref().is_some() && proposed.as_deref() != self.original.as_deref(),
        );
    }
}

fn target_effect(
    sequence: &Sequence,
    target: VisualEffectTargetPayload,
) -> Option<(&Clip, &EffectNode)> {
    let clip = sequence
        .video_tracks
        .iter()
        .filter(|track| !track.is_locked)
        .flat_map(|track| &track.clips)
        .find(|clip| clip.id == target.clip_id)?;
    let effect = clip.effects.iter().find(|effect| effect.id == target.effect_id)?;
    Some((clip, effect))
}

impl Widget for EffectImageInputsDialog {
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
        let row = spacing.interact_height;
        let mut y = content.y;
        self.title.layout(Rect::new(content.x, y, content.width, row));
        y += row + spacing.md;
        let label_width = (content.width * 0.28).min(108.0);
        let value_x = content.x + label_width + spacing.sm;
        let value_width = (content.width - label_width - spacing.sm).max(0.0);
        for (label, value) in [
            (&mut self.port_label, &mut self.port),
            (&mut self.source_label, &mut self.source),
        ] {
            label.layout(Rect::new(content.x, y, label_width, row));
            value.layout(Rect::new(value_x, y, value_width, row));
            y += row + spacing.sm;
        }
        self.status.layout(Rect::new(content.x, y, content.width, row));
        let button_y = content.y + (content.height - row).max(0.0);
        let button_width = ((content.width - spacing.sm) / 2.0).clamp(0.0, 108.0);
        let apply_x = content.x + content.width - button_width;
        self.cancel.layout(Rect::new(
            apply_x - spacing.sm - button_width,
            button_y,
            button_width,
            row,
        ));
        self.apply.layout(Rect::new(apply_x, button_y, button_width, row));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        for dropdown in [&mut self.port, &mut self.source] {
            if dropdown.is_open() && dropdown.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        if matches!(event, UiEvent::KeyDown { key: KeyCode::Escape, .. }) {
            (ctx.dispatch)(app_shell_close_modal_action());
            return EventResult::Handled;
        }
        for child in [
            &mut self.port as &mut dyn Widget,
            &mut self.source,
            &mut self.cancel,
            &mut self.apply,
        ] {
            if child.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        let content = self.surface.content_rect(self.card);
        self.surface.paint_action_divider(
            self.card,
            content.y + content.height - ctx.theme.spacing.interact_height,
            ctx,
        );
        for child in [
            &self.title as &dyn Widget,
            &self.port_label,
            &self.source_label,
            &self.port,
            &self.source,
            &self.status,
            &self.cancel,
            &self.apply,
        ] {
            child.paint(ctx);
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        4
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.port),
            1 => Some(&self.source),
            2 => Some(&self.cancel),
            3 => Some(&self.apply),
            _ => None,
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.port),
            1 => Some(&mut self.source),
            2 => Some(&mut self.cancel),
            3 => Some(&mut self.apply),
            _ => None,
        }
    }
}
