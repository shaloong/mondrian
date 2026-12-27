//! Browser-authored presentation controls. The queue is local to a mounted
//! panel: its events can only change the guest DOM, never dispatch an App action.
use anyhow::{ensure, Result};
use mondrian_ui_core::{PaintContext, Rect, Widget};
use mondrian_ui_widgets::{
    menu::{Dropdown, MenuItem},
    Button, Checkbox, Label, MultilineTextInput, TextInput,
};
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

pub(super) const MAX_CONTROLS: usize = 24;
const MAX_TEXT_BYTES: usize = 4096;
const MAX_LABEL_BYTES: usize = 256;
const MAX_SELECT_OPTIONS: usize = 32;
const MAX_OPTION_LABEL_BYTES: usize = 128;
const MAX_PENDING: usize = 32;

#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SelectOption {
    id: u32,
    label: String,
    enabled: bool,
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Kind {
    Button {},
    Checkbox {
        checked: bool,
    },
    Text {
        value: String,
    },
    Multiline {
        value: String,
    },
    Output {
        value: String,
    },
    Select {
        selected: Option<u32>,
        options: Vec<SelectOption>,
    },
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Placement {
    pub id: u32,
    pub bounds: [f32; 4],
    pub label: String,
    pub enabled: bool,
    pub control: Kind,
}

impl Placement {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.id != 0 && !self.label.contains('\0') && self.label.len() <= MAX_LABEL_BYTES,
            "invalid guest control"
        );
        if let Kind::Text { value } | Kind::Multiline { value } | Kind::Output { value } =
            &self.control
        {
            ensure!(
                value.len() <= MAX_TEXT_BYTES && !value.contains('\0'),
                "invalid guest text"
            );
        }
        if let Kind::Select { selected, options } = &self.control {
            ensure!(
                !options.is_empty() && options.len() <= MAX_SELECT_OPTIONS,
                "invalid guest options"
            );
            for (index, option) in options.iter().enumerate() {
                ensure!(
                    option.id != 0
                        && !option.label.contains('\0')
                        && option.label.len() <= MAX_OPTION_LABEL_BYTES
                        && !options[..index].iter().any(|other| other.id == option.id),
                    "invalid guest option"
                );
            }
            ensure!(
                selected.is_none_or(|id| options.iter().any(|option| option.id == id)),
                "invalid guest selection"
            );
        }
        Ok(())
    }

    /// Inputs must still refer to the published control and its enabled
    /// option identity at submission time, including third-party providers.
    pub fn accepts(&self, input: &Input) -> bool {
        self.enabled
            && self.id == input.id()
            && match (&self.control, input) {
                (Kind::Button {}, Input::Activate { .. })
                | (Kind::Checkbox { .. }, Input::Checkbox { .. })
                | (Kind::Text { .. } | Kind::Multiline { .. }, Input::Text { .. }) => true,
                (Kind::Select { options, .. }, Input::Select { option, .. }) => {
                    options.iter().any(|choice| choice.id == *option && choice.enabled)
                }
                _ => false,
            }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Input {
    Activate { id: u32 },
    Text { id: u32, value: String },
    Checkbox { id: u32, checked: bool },
    Select { id: u32, option: u32 },
}

impl Input {
    pub fn id(&self) -> u32 {
        match self {
            Self::Activate { id }
            | Self::Text { id, .. }
            | Self::Checkbox { id, .. }
            | Self::Select { id, .. } => *id,
        }
    }
}

#[derive(Default)]
pub(super) struct Events {
    pending: VecDeque<Input>,
    overflowed: bool,
}

impl Events {
    fn push(&mut self, event: Input) {
        if let Input::Text { id, .. } = &event
            && matches!(self.pending.back(), Some(Input::Text { id: last, .. }) if last == id)
        {
            // A later text value supersedes the previous one for the same
            // field, but never reorder it across a button or another field.
            *self.pending.back_mut().expect("coalesced text event") = event;
            return;
        }
        if self.pending.len() == MAX_PENDING {
            self.overflowed = true;
            return;
        }
        self.pending.push_back(event);
    }

    pub fn take(&mut self) -> Result<Option<Input>> {
        ensure!(!self.overflowed, "too many pending guest input events");
        Ok(self.pending.pop_front())
    }

    pub fn pending(&self, id: u32) -> bool {
        self.pending.iter().any(|e| e.id() == id)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}
pub(super) type Queue = Rc<RefCell<Events>>;

fn bounded_text(value: &str) -> String {
    let mut end = value.len().min(MAX_TEXT_BYTES);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].replace('\0', "")
}

// A read-only result is drawn by the browser. Its native proxy publishes
// the same semantic content to the OS, without drawing a second copy.
fn output_text(label: &str, value: &str) -> String {
    if label.is_empty() {
        value.to_owned()
    } else {
        format!("{label}: {value}")
    }
}

pub(super) struct SelectControl {
    native: Dropdown,
    label: String,
    selected: Option<u32>,
    options: Vec<SelectOption>,
}

impl SelectControl {
    fn new(p: &Placement, selected: Option<u32>, options: &[SelectOption], events: &Queue) -> Self {
        let queue = events.clone();
        let id = p.id;
        let native = Dropdown::new("", Vec::new())
            .enabled(p.enabled)
            .with_max_visible_items(8)
            .on_local_command(move |command| {
                if let Ok(option) = command.parse::<u32>() {
                    queue.borrow_mut().push(Input::Select { id, option });
                }
            });
        let mut control = Self {
            native,
            label: String::new(),
            selected: None,
            options: Vec::new(),
        };
        control.update(p, selected, options);
        control
    }

    fn update(&mut self, p: &Placement, selected: Option<u32>, options: &[SelectOption]) {
        self.native.set_enabled(p.enabled);
        if self.label == p.label && self.selected == selected && self.options.as_slice() == options
        {
            return;
        }
        let value = selected
            .and_then(|id| options.iter().find(|option| option.id == id))
            .map_or("", |option| option.label.as_str());
        let items = options
            .iter()
            .map(|option| {
                let item = MenuItem::local(&option.label, option.id.to_string())
                    .checked(selected == Some(option.id));
                if option.enabled {
                    item
                } else {
                    item.disabled()
                }
            })
            .collect();
        self.native.set_model(value, items);
        self.native.set_accessibility_name(Some(output_text(&p.label, value)));
        self.label.clone_from(&p.label);
        self.selected = selected;
        self.options = options.to_vec();
    }
}

pub(super) enum Control {
    Button(Box<Button>),
    Checkbox(Box<Checkbox>),
    Text(Box<TextInput>),
    Multiline(Box<MultilineTextInput>),
    Output(Box<Label>),
    Select(Box<SelectControl>),
}

impl Control {
    pub fn new(p: &Placement, events: &Queue) -> Self {
        let queue = events.clone();
        let id = p.id;
        let label = p.label.clone();
        match &p.control {
            Kind::Button {} => Self::Button(Box::new(
                Button::new(label).enabled(p.enabled).on_local_activate(move || {
                    queue.borrow_mut().push(Input::Activate { id });
                }),
            )),
            Kind::Checkbox { checked } => Self::Checkbox(Box::new(
                Checkbox::new(label, *checked).enabled(p.enabled).on_change(move |checked| {
                    queue.borrow_mut().push(Input::Checkbox { id, checked });
                    None
                }),
            )),
            Kind::Text { value } => Self::Text(Box::new(
                TextInput::new(label).with_text(value.clone()).enabled(p.enabled).on_change(
                    move |value| {
                        queue.borrow_mut().push(Input::Text { id, value: bounded_text(value) });
                        None
                    },
                ),
            )),
            Kind::Output { value } => {
                Self::Output(Box::new(Label::new(output_text(&label, value))))
            }
            Kind::Select { selected, options } => {
                Self::Select(Box::new(SelectControl::new(p, *selected, options, events)))
            }
            Kind::Multiline { value } => Self::Multiline(Box::new(
                MultilineTextInput::new(label)
                    .with_text(value.clone())
                    .enabled(p.enabled)
                    .on_change(move |value| {
                        queue.borrow_mut().push(Input::Text { id, value: bounded_text(value) });
                        None
                    }),
            )),
        }
    }

    pub fn update(&mut self, p: &Placement, queued: bool, events: &Queue, bounds: Rect) {
        match (&mut *self, &p.control) {
            (Self::Button(b), Kind::Button {}) => {
                b.set_enabled(p.enabled);
                b.set_label(p.label.clone());
            }
            (Self::Checkbox(c), Kind::Checkbox { checked }) => {
                c.set_enabled(p.enabled);
                c.set_label(p.label.clone());
                if !queued {
                    c.set_checked(*checked);
                }
            }
            (Self::Text(t), Kind::Text { value }) => {
                t.set_enabled(p.enabled);
                t.set_placeholder(p.label.clone());
                if !queued && t.text() != value.as_str() {
                    t.set_text(value.clone());
                }
            }
            (Self::Multiline(t), Kind::Multiline { value }) => {
                t.set_enabled(p.enabled);
                t.set_placeholder(p.label.clone());
                if !queued && t.text() != value.as_str() {
                    t.set_text(value.clone());
                }
            }
            (Self::Output(t), Kind::Output { value }) => {
                t.set_text(output_text(&p.label, value));
            }
            (Self::Select(select), Kind::Select { selected, options }) => {
                select.update(p, *selected, options);
            }
            _ => *self = Self::new(p, events),
        }
        self.widget_mut().layout(bounds);
    }

    pub fn widget(&self) -> &dyn Widget {
        match self {
            Self::Button(w) => w.as_ref(),
            Self::Checkbox(w) => w.as_ref(),
            Self::Text(w) => w.as_ref(),
            Self::Multiline(w) => w.as_ref(),
            Self::Output(w) => w.as_ref(),
            Self::Select(w) => &w.native,
        }
    }

    pub fn widget_mut(&mut self) -> &mut dyn Widget {
        match self {
            Self::Button(w) => w.as_mut(),
            Self::Checkbox(w) => w.as_mut(),
            Self::Text(w) => w.as_mut(),
            Self::Multiline(w) => w.as_mut(),
            Self::Output(w) => w.as_mut(),
            Self::Select(w) => &mut w.native,
        }
    }

    pub fn owns_pointer(&self) -> bool {
        matches!(self, Self::Text(_) | Self::Multiline(_) | Self::Select(_))
    }

    pub fn transient(&self) -> bool {
        self.widget().has_active_pointer_interaction()
            || match self {
                Self::Text(t) => t.is_composing(),
                Self::Multiline(t) => t.is_composing(),
                Self::Select(w) => w.native.is_open(),
                _ => false,
            }
    }

    pub fn paint(&self, ctx: &mut PaintContext) {
        match self {
            Self::Button(b) => b.paint_focus_indicator(ctx),
            Self::Checkbox(c) => c.paint_focus_indicator(ctx),
            Self::Text(t) => t.paint(ctx),
            Self::Multiline(t) => t.paint(ctx),
            Self::Output(_) => {}
            Self::Select(w) => w.native.paint(ctx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_metadata_and_queued_input_require_current_enabled_option_identity() {
        let mut placement = Placement {
            id: 7,
            bounds: [0., 0., 1., 1.],
            label: "Review".into(),
            enabled: true,
            control: Kind::Select {
                selected: Some(10),
                options: vec![
                    SelectOption { id: 10, label: "Draft".into(), enabled: true },
                    SelectOption { id: 11, label: "Locked".into(), enabled: false },
                ],
            },
        };
        placement.validate().unwrap();
        assert!(placement.accepts(&Input::Select { id: 7, option: 10 }));
        assert!(!placement.accepts(&Input::Select { id: 7, option: 11 }));
        assert!(!placement.accepts(&Input::Select { id: 7, option: 12 }));
        assert!(!placement.accepts(&Input::Select { id: 8, option: 10 }));
        assert!(!placement.accepts(&Input::Activate { id: 7 }));

        let Kind::Select { selected, .. } = &mut placement.control else {
            unreachable!()
        };
        *selected = Some(12);
        assert!(placement.validate().is_err());
        let Kind::Select { selected, options } = &mut placement.control else {
            unreachable!()
        };
        *selected = Some(10);
        options[1].id = 10;
        assert!(placement.validate().is_err());
    }
}
