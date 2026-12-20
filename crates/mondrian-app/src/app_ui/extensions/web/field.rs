//! The browser places the slot, but never receives an editing buffer.
use super::{source, Cell, PaintContext, Rc, Widget};
use mondrian_ui_widgets::{Slider, TextInput};

impl source::Command {
    fn slider(&self, value: f32, steps: u16) -> Slider {
        let mut slider =
            Slider::new(value, 0., f32::from(steps)).with_step(1.).enabled(self.enabled);
        slider.set_accessible_name(Some(self.title.clone()));
        slider
    }
}

pub(super) enum Field {
    Range(Box<Slider>),
    Text(Box<TextInput>),
}

impl Field {
    pub fn new(command: &source::Command, changed: &Rc<Cell<bool>>) -> Option<Self> {
        if command.text {
            let signal = changed.clone();
            let input =
                TextInput::new(&command.title).enabled(command.enabled).on_change(move |_| {
                    signal.set(true);
                    None
                });
            Some(Self::Text(Box::new(input)))
        } else {
            let range = command.range?;
            Some(Self::Range(Box::new(
                command.slider(f32::from(range.initial), range.steps),
            )))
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
    pub fn retire(&mut self, command: &source::Command, changed: &Rc<Cell<bool>>) {
        if let Some(mut next) = Self::new(command, changed) {
            match (&*self, &mut next) {
                (Self::Text(old), Self::Text(new)) => new.set_text(old.text().to_owned()),
                (Self::Range(old), Self::Range(new)) => {
                    new.set_value(old.value());
                }
                _ => return,
            }
            *self = next;
        }
    }
}
