//! A shell-local text draft; only Apply emits the existing Sequence transaction.
use crate::app::product_action::SequenceSetMusicalTimeReferencePayload;
use crate::app::ui_actions::{
    app_shell_close_modal_action, app_shell_confirm_musical_time_action,
    app_shell_musical_time_draft_changed_action, MusicalTimeDraftUpdate,
};
use crate::app_ui::localization::{AppUiLocale, Localizer};
use mondrian_core::{
    MusicalMeterChange, MusicalTempoChange, MusicalTimeReference, MusicalTimeSignature,
    MusicalTimeline, SequenceId, TimelineTime,
};
use mondrian_timeline::Sequence;
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, Widget};
use mondrian_ui_widgets::{
    Button, Checkbox, DialogSurface, Label, PanelList, PanelListItem, TextInput,
};

#[derive(Default)]
struct MusicalChangeDraft {
    selected: Option<usize>,
    time: String,
    tempo: String,
    signature: String,
    dirty: bool,
}

const CHANGE_TIME: usize = 3;
const CHANGE_TEMPO: usize = 4;

const CHANGE_SIGNATURE: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
struct MusicalChangeRow {
    time: TimelineTime,
    duration: Option<TimelineTime>,
    signature: Option<MusicalTimeSignature>,
}

impl MusicalChangeDraft {
    fn parse(&self) -> Result<MusicalChangeRow, &'static str> {
        let time = parse_ratio(&self.time)
            .and_then(|(n, d)| to_time(n, d))
            .ok_or("music-invalid-change-time")?;
        let duration = if self.tempo.trim().is_empty() {
            None
        } else {
            Some(parse_bpm(&self.tempo).ok_or("music-invalid-tempo")?)
        };
        let signature = parse_signature(&self.signature)?;
        if duration.is_none() && signature.is_none() {
            return Err("music-empty-change");
        }
        Ok(MusicalChangeRow { time, duration, signature })
    }
}

pub(crate) struct MusicalTimeDraft {
    sequence_id: SequenceId,
    enabled: bool,
    tempo: String,
    origin: String,
    signature: String,
    changes: Vec<MusicalChangeRow>,
}

impl MusicalTimeDraft {
    pub(crate) fn from_sequence(sequence: &Sequence) -> Self {
        let reference = sequence.audio_program.musical_timeline.as_ref();
        let mut changes = Vec::new();
        if let Some(timeline) = reference {
            let mut tempos = timeline.tempo_changes().iter().peekable();
            let mut meters = timeline.meter_changes().iter().peekable();
            while let Some(time) = tempos
                .peek()
                .map(|step| step.time())
                .into_iter()
                .chain(meters.peek().map(|step| step.time))
                .min()
            {
                changes.push(MusicalChangeRow {
                    time,
                    duration: tempos
                        .next_if(|step| step.time() == time)
                        .map(|step| step.quarter_note_duration()),
                    signature: meters.next_if(|step| step.time == time).map(|step| step.signature),
                });
            }
        }
        Self {
            sequence_id: sequence.id,
            enabled: reference.is_some(),
            tempo: reference.map_or_else(
                || "120".into(),
                |r| format_bpm(r.initial_quarter_note_duration()),
            ),
            origin: reference.map_or_else(|| "0".into(), |r| format_time(r.quarter_note_zero())),
            signature: reference
                .and_then(MusicalTimeline::time_signature)
                .map_or_else(String::new, format_signature),
            changes,
        }
    }

    fn payload(&self) -> Result<SequenceSetMusicalTimeReferencePayload, &'static str> {
        let reference = if self.enabled {
            let basis = self.reference()?;
            let mut tempos = Vec::new();
            let mut meters = Vec::new();
            for row in &self.changes {
                if let Some(duration) = row.duration {
                    let tempo = MusicalTempoChange::new(row.time, duration)
                        .map_err(|_| "music-invalid-tempo")?;
                    tempos.push(tempo);
                }
                if let Some(signature) = row.signature {
                    meters.push(MusicalMeterChange { time: row.time, signature });
                }
            }
            Some(
                MusicalTimeline::with_tempo_changes(basis, tempos.into())
                    .and_then(|timeline| timeline.with_meter_changes(meters.into()))
                    .map_err(|_| "music-duplicate-change-time")?,
            )
        } else {
            None
        };
        Ok(SequenceSetMusicalTimeReferencePayload { sequence_id: self.sequence_id, reference })
    }

    fn reference(&self) -> Result<MusicalTimeReference, &'static str> {
        let duration = parse_bpm(&self.tempo).ok_or("music-invalid-tempo")?;
        let origin = parse_ratio(&self.origin)
            .and_then(|(n, d)| to_time(n, d))
            .ok_or("music-invalid-origin")?;
        let signature = parse_signature(&self.signature)?;
        MusicalTimeReference::new(origin, duration)
            .map(|basis| basis.with_time_signature(signature))
            .map_err(|_| "music-invalid-tempo")
    }
}

fn parse_signature(text: &str) -> Result<Option<MusicalTimeSignature>, &'static str> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let invalid = "music-invalid-signature";
    let (n, d) = text.trim().split_once('/').ok_or(invalid)?;
    MusicalTimeSignature::new(
        n.trim().parse().map_err(|_| invalid)?,
        d.trim().parse().map_err(|_| invalid)?,
    )
    .map(Some)
    .map_err(|_| invalid)
}

fn format_signature(signature: MusicalTimeSignature) -> String {
    format!("{}/{}", signature.numerator(), signature.denominator())
}

fn format_time(time: TimelineTime) -> String {
    format_ratio(i128::from(time.numerator()), i128::from(time.denominator()))
}

fn format_bpm(duration: TimelineTime) -> String {
    format_ratio(
        60 * i128::from(duration.denominator()),
        i128::from(duration.numerator()),
    )
}

fn parse_bpm(text: &str) -> Option<TimelineTime> {
    let (n, d) = parse_ratio(text).filter(|(n, _)| *n > 0)?;
    let divisor = gcd(n as u128, 60) as i128;
    to_time(d.checked_mul(60 / divisor)?, n / divisor)
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn format_ratio(n: i128, d: i128) -> String {
    let divisor = gcd(n.unsigned_abs(), d as u128) as i128;
    let (n, d) = (n / divisor, d / divisor);
    if d == 1 {
        n.to_string()
    } else {
        format!("{n}/{d}")
    }
}

fn to_time(n: i128, d: i128) -> Option<TimelineTime> {
    let divisor = gcd(n.unsigned_abs(), d as u128) as i128;
    TimelineTime::new(
        i64::try_from(n / divisor).ok()?,
        i64::try_from(d / divisor).ok()?,
    )
    .ok()
}

/// Deliberately finite decimal/fraction grammar. Never reinterpret NaN, exponent,
/// overflow or an incomplete edit as zero; invalid text stays in the local draft.
fn parse_ratio(text: &str) -> Option<(i128, i128)> {
    let text = text.trim();
    if text.is_empty() || text.len() > 128 {
        return None;
    }
    let (n, d) = if let Some((n, d)) = text.split_once('/') {
        (
            n.trim().parse::<i128>().ok()?,
            d.trim().parse::<i128>().ok()?,
        )
    } else {
        let (sign, digits) = if let Some(rest) = text.strip_prefix('-') {
            ("-", rest)
        } else {
            ("", text.strip_prefix('+').unwrap_or(text))
        };
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        if whole.is_empty() && fraction.is_empty()
            || !whole.bytes().chain(fraction.bytes()).all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let fraction = fraction.trim_end_matches('0');
        let d = 10_i128.checked_pow(u32::try_from(fraction.len()).ok()?)?;
        let n = format!(
            "{sign}{}{fraction}",
            if whole.is_empty() { "0" } else { whole }
        )
        .parse::<i128>()
        .ok()?;
        (n, d)
    };
    if d <= 0 {
        return None;
    }
    let divisor = gcd(n.unsigned_abs(), d as u128) as i128;
    Some((n / divisor, d / divisor))
}

pub struct MusicalTimeDialog {
    id: WidgetId,
    draft: MusicalTimeDraft,
    localizer: Localizer,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    title: Label,
    description: Label,
    enabled: Checkbox,
    labels: [Label; 6],
    inputs: [TextInput; 6],
    changes_label: Label,
    changes: PanelList,
    change: MusicalChangeDraft,
    change_error: Option<&'static str>,
    new_change: Button,
    save_change: Button,
    remove_change: Button,
    error: Label,
    cancel: Button,
    apply: Button,
}

impl MusicalTimeDialog {
    pub(crate) fn new(draft: MusicalTimeDraft, locale: AppUiLocale) -> Self {
        let localizer = Localizer::new(locale).expect("bundled UI catalogs must be valid");
        let keys = [
            "music-tempo",
            "music-origin",
            "music-signature",
            "music-change-time",
            "music-change-tempo",
            "music-change-signature",
        ];
        let updates: [fn(String) -> MusicalTimeDraftUpdate; 6] = [
            MusicalTimeDraftUpdate::Tempo,
            MusicalTimeDraftUpdate::Origin,
            MusicalTimeDraftUpdate::Signature,
            MusicalTimeDraftUpdate::ChangeTime,
            MusicalTimeDraftUpdate::ChangeTempo,
            MusicalTimeDraftUpdate::ChangeSignature,
        ];
        let inputs = std::array::from_fn(|i| {
            TextInput::new(localizer.text(keys[i])).on_change(move |text| {
                app_shell_musical_time_draft_changed_action(updates[i](text.into()))
            })
        });
        let labels = keys.map(|key| Label::new(localizer.text(key)).muted().with_padding(0.0, 0.0));
        let mut dialog = Self {
            id: WidgetId::new(),
            draft,
            surface: DialogSurface::new(Size::new(480.0, 500.0), Size::new(680.0, 548.0))
                .with_content_padding(24.0),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title: Label::new(localizer.text("music-title"))
                .popover_foreground()
                .with_font_size(18.0)
                .with_padding(0.0, 0.0),
            description: Label::new(localizer.text("music-description"))
                .muted()
                .wrapped()
                .with_padding(0.0, 0.0),
            enabled: Checkbox::new(localizer.text("music-enabled"), false).on_change(|enabled| {
                app_shell_musical_time_draft_changed_action(MusicalTimeDraftUpdate::Enabled(
                    enabled,
                ))
            }),
            labels,
            inputs,
            changes_label: Label::new(localizer.text("music-changes"))
                .muted()
                .with_padding(0.0, 0.0),
            changes: PanelList::new(localizer.text("music-changes"), Vec::new())
                .with_embedded_panel_chrome()
                .with_row_height(30.0)
                .on_select(|index, _| {
                    app_shell_musical_time_draft_changed_action(
                        MusicalTimeDraftUpdate::SelectMusicalChange(index),
                    )
                }),
            change: MusicalChangeDraft::default(),
            change_error: None,
            new_change: Button::new(localizer.text("music-new-change")).on_click(
                app_shell_musical_time_draft_changed_action(
                    MusicalTimeDraftUpdate::NewOrDiscardMusicalChange,
                ),
            ),
            save_change: Button::new(localizer.text("music-save-change")).on_click(
                app_shell_musical_time_draft_changed_action(
                    MusicalTimeDraftUpdate::SaveMusicalChange,
                ),
            ),
            remove_change: Button::new(localizer.text("music-remove-change")).minimal().on_click(
                app_shell_musical_time_draft_changed_action(
                    MusicalTimeDraftUpdate::RemoveMusicalChange,
                ),
            ),
            error: Label::new("")
                .with_semantic_color(mondrian_ui_widgets::label::LabelColor::Destructive)
                .wrapped()
                .with_padding(0.0, 0.0),
            cancel: Button::new(localizer.text("sequence-cancel"))
                .secondary()
                .on_click(app_shell_close_modal_action()),
            apply: Button::new(localizer.text("sequence-apply"))
                .primary()
                .on_click(app_shell_confirm_musical_time_action()),
            localizer,
        };
        dialog.synchronize_changes();
        dialog.synchronize_controls();
        dialog
    }

    pub(crate) fn payload(&self) -> Option<SequenceSetMusicalTimeReferencePayload> {
        if self.inputs.iter().any(TextInput::is_composing)
            || (self.draft.enabled && self.change.dirty)
        {
            return None;
        }
        self.draft.payload().ok()
    }

    pub(crate) fn apply_update(&mut self, update: MusicalTimeDraftUpdate) {
        match update {
            MusicalTimeDraftUpdate::Enabled(enabled) => {
                self.draft.enabled = enabled;
                self.synchronize_changes();
            }
            MusicalTimeDraftUpdate::Tempo(value) => self.draft.tempo = value,
            MusicalTimeDraftUpdate::Origin(value) => self.draft.origin = value,
            MusicalTimeDraftUpdate::Signature(value) => self.draft.signature = value,
            MusicalTimeDraftUpdate::ChangeTime(value) => {
                self.change.time = value;
                self.mark_change_dirty();
            }
            MusicalTimeDraftUpdate::ChangeTempo(value) => {
                self.change.tempo = value;
                self.mark_change_dirty();
            }
            MusicalTimeDraftUpdate::ChangeSignature(value) => {
                self.change.signature = value;
                self.mark_change_dirty();
            }
            MusicalTimeDraftUpdate::SelectMusicalChange(index) if self.draft.enabled => {
                if self.change.dirty {
                    self.changes.set_selected(self.change.selected);
                } else {
                    self.select_change(Some(index));
                }
            }
            MusicalTimeDraftUpdate::NewOrDiscardMusicalChange if self.draft.enabled => {
                let restore = if self.change.dirty {
                    self.change.selected
                } else {
                    None
                };
                self.select_change(restore);
            }
            MusicalTimeDraftUpdate::SaveMusicalChange
                if self.draft.enabled
                    && self.change.dirty
                    && !self.inputs[CHANGE_TIME..].iter().any(TextInput::is_composing) =>
            {
                if let Err(error) = self.save_musical_change() {
                    self.change_error = Some(error);
                }
            }
            MusicalTimeDraftUpdate::RemoveMusicalChange
                if self.draft.enabled && !self.change.dirty =>
            {
                if let Some(index) = self.change.selected {
                    self.draft.changes.remove(index);
                    self.synchronize_changes();
                    self.select_change(None);
                }
            }
            _ => return,
        }
        self.synchronize_controls();
    }

    fn mark_change_dirty(&mut self) {
        self.change.dirty = true;
        self.change_error = None;
    }

    fn select_change(&mut self, index: Option<usize>) {
        self.change = match index.and_then(|i| self.draft.changes.get(i).map(|point| (i, point))) {
            Some((i, point)) => MusicalChangeDraft {
                selected: Some(i),
                time: format_time(point.time),
                tempo: point.duration.map_or_else(String::new, format_bpm),
                signature: point.signature.map_or_else(String::new, format_signature),
                dirty: false,
            },
            None => MusicalChangeDraft::default(),
        };
        self.change_error = None;
        self.changes.set_selected(self.change.selected);
    }

    fn save_musical_change(&mut self) -> Result<(), &'static str> {
        let point = self.change.parse()?;
        let changes = &mut self.draft.changes;
        let position = match changes.binary_search_by_key(&point.time, |p| p.time) {
            Ok(index) if self.change.selected == Some(index) => index,
            Ok(_) => return Err("music-duplicate-change-time"),
            Err(index) => index,
        };
        let position = match self.change.selected {
            Some(old) => {
                changes.remove(old);
                position - usize::from(old < position)
            }
            None => position,
        };
        changes.insert(position, point);
        self.synchronize_changes();
        self.select_change(Some(position));
        Ok(())
    }

    fn synchronize_changes(&mut self) {
        self.changes.set_items(
            self.draft
                .changes
                .iter()
                .map(|point| {
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("time", format_time(point.time));
                    if let Some(duration) = point.duration {
                        args.set("tempo", format_bpm(duration));
                    }
                    if let Some(signature) = point.signature {
                        args.set("signature", format_signature(signature));
                    }
                    let key = match (point.duration, point.signature) {
                        (Some(_), Some(_)) => "music-change-tempo-signature-row",
                        (Some(_), None) => "music-change-row",
                        _ => "music-change-signature-row",
                    };
                    PanelListItem::new(self.localizer.format(key, Some(&args)))
                        .disabled(!self.draft.enabled)
                })
                .collect(),
        );
        self.changes.set_selected(self.change.selected);
    }

    fn synchronize_controls(&mut self) {
        self.enabled.set_checked(self.draft.enabled);
        for (input, value) in self.inputs.iter_mut().zip([
            &self.draft.tempo,
            &self.draft.origin,
            &self.draft.signature,
            &self.change.time,
            &self.change.tempo,
            &self.change.signature,
        ]) {
            input.set_enabled(self.draft.enabled);
            if input.text() != value {
                input.set_text(value.clone());
            }
        }
        self.new_change.set_enabled(self.draft.enabled);
        let new_label = if self.change.dirty {
            "music-discard-change-edit"
        } else {
            "music-new-change"
        };
        self.new_change.set_label(self.localizer.text(new_label));
        self.save_change.set_enabled(self.draft.enabled && self.change.dirty);
        self.remove_change.set_enabled(
            self.draft.enabled && !self.change.dirty && self.change.selected.is_some(),
        );
        let error = if self.draft.enabled {
            self.change_error
                .or_else(|| self.draft.reference().err())
                .or_else(|| self.change.dirty.then_some("music-save-change-before-apply"))
        } else {
            None
        };
        self.apply.set_enabled(error.is_none());
        self.error
            .set_text(error.map_or_else(String::new, |key| self.localizer.text(key)));
    }
}

impl Widget for MusicalTimeDialog {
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
        self.title.layout(Rect::new(content.x, content.y, content.width, 30.0));
        self.description
            .layout(Rect::new(content.x, content.y + 36.0, content.width, 42.0));
        self.enabled.layout(Rect::new(content.x, content.y + 82.0, content.width, 28.0));

        let bottom = content.y + content.height;
        let layout_fields = |labels: &mut [Label], inputs: &mut [TextInput], y| {
            let count = labels.len() as f32;
            let width = (content.width - (count - 1.0) * 8.0) / count;
            for (index, (label, input)) in labels.iter_mut().zip(inputs).enumerate() {
                let x = content.x + index as f32 * (width + 8.0);
                label.layout(Rect::new(x, y, width, 20.0));
                input.layout(Rect::new(x, y + 22.0, width, 32.0));
            }
        };
        layout_fields(
            &mut self.labels[..CHANGE_TIME],
            &mut self.inputs[..CHANGE_TIME],
            content.y + 114.0,
        );
        layout_fields(
            &mut self.labels[CHANGE_TIME..],
            &mut self.inputs[CHANGE_TIME..],
            bottom - 172.0,
        );
        let list_top = content.y + 196.0;
        self.changes_label
            .layout(Rect::new(content.x, list_top - 22.0, content.width, 20.0));
        self.changes.layout(Rect::new(
            content.x,
            list_top,
            content.width,
            bottom - 180.0 - list_top,
        ));
        let buttons = [
            &mut self.new_change,
            &mut self.save_change,
            &mut self.remove_change,
        ];
        let width = (content.width - 16.0) / 3.0;
        for (i, button) in buttons.into_iter().enumerate() {
            button.layout(Rect::new(
                content.x + i as f32 * (width + 8.0),
                bottom - 112.0,
                width,
                30.0,
            ));
        }
        self.error.layout(Rect::new(content.x, bottom - 76.0, content.width, 40.0));
        self.cancel.layout(Rect::new(
            content.x + content.width - 208.0,
            bottom - 32.0,
            100.0,
            32.0,
        ));
        self.apply.layout(Rect::new(
            content.x + content.width - 100.0,
            bottom - 32.0,
            100.0,
            32.0,
        ));
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if self.inputs.iter().any(TextInput::is_composing) {
            if matches!(event, UiEvent::MouseDown { position, .. } | UiEvent::MouseUp { position, .. }
                if self.apply.hit_test(*position) || self.save_change.hit_test(*position))
            {
                return EventResult::Handled;
            }
            for input in &mut self.inputs {
                if input.is_composing() && input.event(event, ctx) == EventResult::Handled {
                    return EventResult::Handled;
                }
            }
        }
        match event {
            UiEvent::KeyDown { key: KeyCode::Escape, .. } => {
                (ctx.dispatch)(app_shell_close_modal_action());
                return EventResult::Handled;
            }
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers }
                if *modifiers == Modifiers::none() =>
            {
                let save_row = self.draft.enabled
                    && self.change.dirty
                    && self.inputs[CHANGE_TIME..].iter().any(|input| input.is_focused());
                if save_row {
                    (ctx.dispatch)(app_shell_musical_time_draft_changed_action(
                        MusicalTimeDraftUpdate::SaveMusicalChange,
                    ));
                } else if self.payload().is_some() {
                    (ctx.dispatch)(app_shell_confirm_musical_time_action());
                }
                return EventResult::Handled;
            }
            UiEvent::MouseDown { position, .. }
                if self.surface.is_outside_card(self.card, *position) =>
            {
                return EventResult::Handled
            }
            _ => {}
        }
        for i in 0..self.child_count() {
            if self
                .child_mut(i)
                .is_some_and(|child| child.event(event, ctx) == EventResult::Handled)
            {
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }
    fn before_child_event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if matches!(event, UiEvent::KeyDown { key: KeyCode::Escape, modifiers }
            if *modifiers == Modifiers::none())
            && !self.inputs.iter().any(TextInput::is_composing)
        {
            (ctx.dispatch)(app_shell_close_modal_action());
            return EventResult::Handled;
        }
        EventResult::Ignored
    }
    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        let content = self.surface.content_rect(self.card);
        self.surface
            .paint_action_divider(self.card, content.y + content.height - 32.0, ctx);
        for i in 0..self.child_count() {
            if let Some(child) = self.child(i) {
                child.paint(ctx);
            }
        }
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_count(&self) -> usize {
        23
    }
    fn child(&self, i: usize) -> Option<&dyn Widget> {
        match i {
            0 => Some(&self.title),
            1 => Some(&self.description),
            2 => Some(&self.enabled),
            3..=5 => Some(&self.labels[i - 3]),
            6..=8 => Some(&self.inputs[i - 6]),
            9 => Some(&self.changes_label),
            10 => Some(&self.changes),
            11 => Some(&self.labels[CHANGE_TIME]),
            12 => Some(&self.inputs[CHANGE_TIME]),
            13 => Some(&self.labels[CHANGE_TEMPO]),
            14 => Some(&self.inputs[CHANGE_TEMPO]),
            15 => Some(&self.labels[CHANGE_SIGNATURE]),
            16 => Some(&self.inputs[CHANGE_SIGNATURE]),
            17 => Some(&self.new_change),
            18 => Some(&self.save_change),
            19 => Some(&self.remove_change),
            20 => Some(&self.error),
            21 => Some(&self.cancel),
            22 => Some(&self.apply),
            _ => None,
        }
    }
    fn child_mut(&mut self, i: usize) -> Option<&mut dyn Widget> {
        match i {
            0 => Some(&mut self.title),
            1 => Some(&mut self.description),
            2 => Some(&mut self.enabled),
            3..=5 => Some(&mut self.labels[i - 3]),
            6..=8 => Some(&mut self.inputs[i - 6]),
            9 => Some(&mut self.changes_label),
            10 => Some(&mut self.changes),
            11 => Some(&mut self.labels[CHANGE_TIME]),
            12 => Some(&mut self.inputs[CHANGE_TIME]),
            13 => Some(&mut self.labels[CHANGE_TEMPO]),
            14 => Some(&mut self.inputs[CHANGE_TEMPO]),
            15 => Some(&mut self.labels[CHANGE_SIGNATURE]),
            16 => Some(&mut self.inputs[CHANGE_SIGNATURE]),
            17 => Some(&mut self.new_change),
            18 => Some(&mut self.save_change),
            19 => Some(&mut self.remove_change),
            20 => Some(&mut self.error),
            21 => Some(&mut self.cancel),
            22 => Some(&mut self.apply),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
