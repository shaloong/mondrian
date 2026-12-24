use mondrian_audio::{AudioProcessorHostError, ClapAudioPortPreset};
use mondrian_core::{AudioChannelLayout, ExecutionCancellationToken, SequenceId};
use mondrian_editor_state::{Action, AuthoringSessionId};
use mondrian_timeline::{
    inspect_audio_processor_rack, AudioProcessorRackAddress, AudioProcessorRackPlacement,
};
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, Widget};
use mondrian_ui_widgets::{Button, DialogSurface, Dropdown, Label, MenuItem};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::app::product_action::{
    AudioProcessorInsertClapPayload, AudioProductAction, ProductAction,
};
use crate::app::ui_actions::{app_shell_close_modal_action, APP_SHELL_NAMESPACE};
use crate::app::AppState;

use super::localization::{AppUiLocale, Localizer};

pub(super) const OPEN: &str = "choose_clap_audio_port_preset";
pub(super) const SELECT: &str = "select_clap_audio_port_preset";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenRequest {
    pub(super) address: AudioProcessorRackAddress,
    pub(super) plugin_id: String,
    plugin_label: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Choice {
    ticket: Uuid,
    index: usize,
}

pub(super) fn open_action(
    address: AudioProcessorRackAddress,
    plugin_id: &str,
    plugin_label: &str,
) -> Action {
    shell_action(
        OPEN,
        OpenRequest {
            address,
            plugin_id: plugin_id.into(),
            plugin_label: plugin_label.into(),
        },
    )
}

fn shell_action(name: &str, value: impl Serialize) -> Action {
    Action::Custom {
        namespace: APP_SHELL_NAMESPACE.into(),
        name: name.into(),
        payload: serde_json::json!(value),
    }
}

type PresetResult = Result<Vec<ClapAudioPortPreset>, AudioProcessorHostError>;
pub(super) struct PresetQuery {
    cancellation: ExecutionCancellationToken,
    thread: Option<std::thread::JoinHandle<PresetResult>>,
}

impl PresetQuery {
    pub(super) fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub(super) fn poll(&mut self) -> Option<PresetResult> {
        if !self.thread.as_ref().is_some_and(|thread| thread.is_finished()) {
            return None;
        }
        Some(self.thread.take()?.join().unwrap_or_else(|_| {
            Err(AudioProcessorHostError::Unavailable(
                "CLAP preset discovery panicked".into(),
            ))
        }))
    }

    pub(super) fn finish_until(&mut self, deadline: Instant) -> bool {
        self.cancel();
        while self.thread.is_some() {
            if self.poll().is_some() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(1)));
        }
        true
    }
}

impl Drop for PresetQuery {
    fn drop(&mut self) {
        // The discovery supervisor retires its native child on cancellation.
        // The UI thread must not join a pending filesystem or OS operation.
        self.cancel();
        let _ = self.poll();
    }
}

pub struct ClapPortPresetDialog {
    id: WidgetId,
    ticket: Uuid,
    target: OpenRequest,
    session: AuthoringSessionId,
    sequence: SequenceId,
    layout: AudioChannelLayout,
    localizer: Localizer,
    presets: Vec<ClapAudioPortPreset>,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    title: Label,
    status: Label,
    dropdown: Option<Dropdown>,
    cancel: Button,
}

impl ClapPortPresetDialog {
    pub(super) fn start(
        state: &AppState,
        request: OpenRequest,
        locale: AppUiLocale,
    ) -> std::io::Result<Option<(Self, PresetQuery)>> {
        let Some(catalog) = state.clap_catalog_for_preset_query() else {
            return Ok(None);
        };
        let Some((session, sequence, layout)) = Self::target_context(state, request.address) else {
            return Ok(None);
        };
        let plugin_id = request.plugin_id.clone();
        let cancellation = ExecutionCancellationToken::new();
        let worker = cancellation.clone();
        let thread = std::thread::Builder::new()
            .name("clap-port-presets".into())
            .spawn(move || catalog.audio_port_presets(&plugin_id, layout, &worker))?;
        Ok(Some((
            Self::new(request, (session, sequence, layout), locale),
            PresetQuery { cancellation, thread: Some(thread) },
        )))
    }

    fn new(
        request: OpenRequest,
        (session, sequence, layout): (AuthoringSessionId, SequenceId, AudioChannelLayout),
        locale: AppUiLocale,
    ) -> Self {
        let localizer = Localizer::new(locale).expect("bundled UI catalogs");
        Self {
            id: WidgetId::new(),
            ticket: Uuid::new_v4(),
            title: Label::new(localizer.format_text(
                "clap-port-preset-title",
                "plugin",
                &request.plugin_label,
            ))
            .popover_foreground()
            .with_font_size(18.0),
            status: Label::new(localizer.text("clap-port-preset-loading")).muted().wrapped(),
            cancel: Button::new(localizer.text("pending-close-cancel"))
                .secondary()
                .on_click(app_shell_close_modal_action()),
            target: request,
            session,
            sequence,
            layout,
            localizer,
            presets: Vec::new(),
            surface: DialogSurface::new(Size::new(300.0, 144.0), Size::new(490.0, 164.0))
                .with_content_padding(18.0),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            dropdown: None,
        }
    }

    fn target_context(
        state: &AppState,
        address: AudioProcessorRackAddress,
    ) -> Option<(AuthoringSessionId, SequenceId, AudioChannelLayout)> {
        if state.project_lifecycle_blocks_actions() {
            return None;
        }
        let sequence = state.active_sequence()?;
        let rack = inspect_audio_processor_rack(sequence, &address).ok()?;
        rack.is_editable().then_some((
            state.authoring_session_id()?,
            sequence.id,
            sequence.settings.audio_channel_layout,
        ))
    }

    pub(super) fn is_current(&self, state: &AppState) -> bool {
        Self::target_context(state, self.target.address)
            == Some((self.session, self.sequence, self.layout))
    }

    pub(super) fn finish(&mut self, result: PresetResult) {
        self.presets = match result {
            Ok(presets) => presets,
            Err(error) => {
                tracing::warn!(%error, plugin_id = %self.target.plugin_id, "CLAP port preset discovery failed");
                self.status.set_text(self.localizer.text("clap-port-preset-unavailable"));
                return;
            }
        };
        if self.presets.is_empty() {
            self.status.set_text(self.localizer.text("clap-port-preset-empty"));
            return;
        }
        let unnamed = self.localizer.text("clap-port-preset-unnamed");
        self.dropdown = Some(Dropdown::new(
            self.localizer.text("clap-port-preset-select"),
            self.presets
                .iter()
                .enumerate()
                .map(|(index, preset)| {
                    let name = preset.name.as_deref().unwrap_or(&unnamed);
                    let name = match preset.main_input {
                        mondrian_audio::ClapMainAudioInput::Converted(layout) => {
                            std::borrow::Cow::Owned(format!("{name} ({layout})"))
                        }
                        _ => std::borrow::Cow::Borrowed(name),
                    };
                    let label = format!(
                        "{name} · {}/{} · #{}",
                        preset.input_ports, preset.output_ports, preset.selection.id
                    );
                    MenuItem::new(
                        label,
                        shell_action(SELECT, Choice { ticket: self.ticket, index }),
                    )
                })
                .collect(),
        ));
        self.layout(self.bounds);
    }

    pub(super) fn action(&self, choice: Choice, state: &AppState) -> Option<Action> {
        if choice.ticket != self.ticket || !self.is_current(state) {
            return None;
        }
        let preset = self.presets.get(choice.index)?;
        Some(
            ProductAction::Audio(AudioProductAction::InsertClapProcessor(
                AudioProcessorInsertClapPayload {
                    address: self.target.address,
                    plugin_id: self.target.plugin_id.clone(),
                    audio_port_configuration: Some(preset.selection),
                    placement: AudioProcessorRackPlacement::End,
                },
            ))
            .into_external_action(),
        )
    }
}

impl Widget for ClapPortPresetDialog {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, _: LayoutConstraint) -> Size {
        self.surface.preferred_size()
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.card = self.surface.card_rect(bounds);
        let content = self.surface.content_rect(self.card);
        let row = mondrian_ui_theme::current_theme().spacing.interact_height;
        self.title.layout(Rect::new(content.x, content.y, content.width, row));
        let choice = Rect::new(content.x, content.y + row + 8.0, content.width, row);
        self.status.layout(choice);
        if let Some(dropdown) = &mut self.dropdown {
            dropdown.layout(choice);
        }
        let width = content.width.min(100.0);
        self.cancel.layout(Rect::new(
            content.x + content.width - width,
            content.y + content.height - row,
            width,
            row,
        ));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let Some(dropdown) = &mut self.dropdown
            && dropdown.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        if matches!(event, UiEvent::KeyDown { key: KeyCode::Escape, .. }) {
            (ctx.dispatch)(app_shell_close_modal_action());
            return EventResult::Handled;
        }
        self.cancel.event(event, ctx)
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        let content = self.surface.content_rect(self.card);
        self.surface.paint_action_divider(
            self.card,
            content.y + content.height - ctx.theme.spacing.interact_height,
            ctx,
        );
        self.title.paint(ctx);
        if let Some(dropdown) = &self.dropdown {
            dropdown.paint(ctx);
        } else {
            self.status.paint(ctx);
        }
        self.cancel.paint(ctx);
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_count(&self) -> usize {
        1 + usize::from(self.dropdown.is_some())
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.cancel),
            1 => self.dropdown.as_ref().map(|child| child as &dyn Widget),
            _ => None,
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.cancel),
            1 => self.dropdown.as_mut().map(|child| child as &mut dyn Widget),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_query_shutdown_cancels_and_accounts_for_the_join_deadline() {
        let cancellation = ExecutionCancellationToken::new();
        let worker = cancellation.clone();
        let (release, wait) = std::sync::mpsc::sync_channel(0);
        let thread = std::thread::spawn(move || {
            wait.recv().unwrap();
            assert!(worker.is_canceled());
            Ok(Vec::new())
        });
        let mut query = PresetQuery { cancellation, thread: Some(thread) };
        assert!(!query.finish_until(Instant::now()));
        assert!(query.cancellation.is_canceled());
        release.send(()).unwrap();
        assert!(query.finish_until(Instant::now() + Duration::from_secs(5)));
        assert!(query.thread.is_none());
    }
    use mondrian_timeline::audio::ClapAudioPortConfigurationSelection;
    use mondrian_timeline::{AudioChannelStripOwner, AudioChannelStripRack, Sequence};

    #[test]
    fn clap_preset_choice_uses_the_confirmed_offer_and_expires_with_the_author() {
        let mut state = AppState::new();
        let sequence = Sequence::new("CLAP layout");
        let address = AudioProcessorRackAddress::ChannelStrip {
            owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
            rack: AudioChannelStripRack::PreFader,
        };
        state.test_set_sequence(Some(sequence.clone()));
        let target = ClapPortPresetDialog::target_context(&state, address).expect("current rack");
        let mut dialog = ClapPortPresetDialog::new(
            OpenRequest {
                address,
                plugin_id: "test.fixture".into(),
                plugin_label: "Fixture".into(),
            },
            target,
            AppUiLocale::EnUs,
        );
        let selection = ClapAudioPortConfigurationSelection { id: 11, binary_sha256: [7; 32] };
        dialog.finish(Ok(vec![ClapAudioPortPreset {
            selection,
            name: Some("Main + Aux".into()),
            main_input: mondrian_audio::ClapMainAudioInput::Present,
            input_ports: 1,
            output_ports: 2,
        }]));
        let selected = || Choice { ticket: dialog.ticket, index: 0 };
        let expected = ProductAction::Audio(AudioProductAction::InsertClapProcessor(
            AudioProcessorInsertClapPayload {
                address,
                plugin_id: "test.fixture".into(),
                audio_port_configuration: Some(selection),
                placement: AudioProcessorRackPlacement::End,
            },
        ))
        .into_external_action();
        assert_eq!(dialog.action(selected(), &state), Some(expected));
        assert!(dialog.action(Choice { ticket: Uuid::new_v4(), index: 0 }, &state).is_none());
        assert!(dialog.action(Choice { ticket: dialog.ticket, index: 1 }, &state).is_none());
        state.test_set_sequence(None);
        state.test_set_sequence(Some(sequence));
        assert_ne!(state.authoring_session_id(), Some(target.0));
        assert!(dialog.action(selected(), &state).is_none());
    }
}
