//! The browser places the slot, but never receives an editing buffer.
use super::{source, Cell, PaintContext, Rc, Widget};
use mondrian_ui_widgets::{Slider, TextInput};

pub(super) enum Field {
    Range(Box<Slider>),
    Text(Box<TextInput>),
}

impl Field {
    pub fn new(model: &source::Input, slot: usize, changed: &Rc<Cell<bool>>) -> Self {
        let spec = &model.fields[slot];
        let command = &model.commands[spec.command];
        if let Some(range) = spec.range {
            let mut slider = Slider::new(f32::from(range.initial), 0., f32::from(range.steps))
                .with_step(1.)
                .enabled(command.enabled);
            slider.set_accessible_name(Some(format!("{} · {}", command.title, spec.label)));
            Self::Range(Box::new(slider))
        } else {
            let signal = changed.clone();
            let input = TextInput::new(&spec.label).enabled(command.enabled).on_change(move |_| {
                signal.set(true);
                None
            });
            Self::Text(Box::new(input))
        }
    }

    pub fn widget(&self) -> &dyn Widget {
        match self {
            Self::Range(s) => s.as_ref(),
            Self::Text(t) => t.as_ref(),
        }
    }

    pub fn widget_mut(&mut self) -> &mut dyn Widget {
        match self {
            Self::Range(s) => s.as_mut(),
            Self::Text(t) => t.as_mut(),
        }
    }

    pub fn paint(&self, ctx: &mut PaintContext) {
        match self {
            Self::Range(s) => s.paint_focus_indicator(ctx),
            Self::Text(t) => t.paint(ctx),
        }
    }

    // Remount on visibility changes. Drop focus, undo and IME preedit,
    // retain only committed content.
    pub fn retire(&mut self, model: &source::Input, slot: usize, changed: &Rc<Cell<bool>>) {
        let mut next = Self::new(model, slot, changed);
        next.restore_value(self);
        *self = next;
    }

    pub fn restore_value(&mut self, previous: &Self) {
        match (previous, self) {
            (Self::Text(old), Self::Text(new)) => new.set_text(old.text().to_owned()),
            (Self::Range(old), Self::Range(new)) => {
                new.set_value(old.value());
            }
            _ => {}
        }
    }
}
