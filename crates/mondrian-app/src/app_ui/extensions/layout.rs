//! The projection keeps host actions. Widgets receive labels and local command
//! names, never invocation payloads, parameter addresses or project state.
use super::{
    broker::{EditTarget, Field, Setting},
    dock::{self, Row},
    manifest::{Package, Window},
    AppState, Localizer, Snapshot,
};
use anyhow::{ensure, Result};
use mondrian_ui_core::Widget;
use mondrian_ui_widgets::{Button, FlexChild, FlexContainer, Label};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Layout<B = String, V = Field> {
    Row(Vec<Self>),
    Column(Vec<Self>),
    Button(B),
    Value(V),
}

#[derive(Clone, Debug)]
pub(super) struct Control {
    pub id: String,
    pub row: Row,
}

pub(super) type Content = Layout<Control, String>;

impl Layout {
    pub(super) fn validate(&self, package: &Package) -> Result<()> {
        let mut remaining = 32;
        self.check(package, 1, &mut remaining)
    }
    fn check(&self, package: &Package, depth: usize, remaining: &mut usize) -> Result<()> {
        ensure!(*remaining > 0 && depth <= 5, "panel layout exceeds budget");
        *remaining -= 1;
        match self {
            Self::Row(children) | Self::Column(children) => {
                ensure!(
                    !children.is_empty() && children.len() <= 8,
                    "invalid panel group"
                );
                for child in children {
                    child.check(package, depth + 1, remaining)?;
                }
            }
            Self::Button(id) => ensure!(
                package.commands.iter().any(|c| c.id == *id),
                "unknown button command"
            ),
            Self::Value(_) => (),
        }
        Ok(())
    }

    pub(super) fn reads_selection(&self) -> bool {
        match self {
            Self::Value(_) => true,
            Self::Button(_) => false,
            Self::Row(children) | Self::Column(children) => {
                children.iter().any(Self::reads_selection)
            }
        }
    }
    fn resolve(
        &self,
        button: &impl Fn(&str) -> Control,
        value: &impl Fn(Field) -> String,
    ) -> Content {
        let child = |node: &Self| node.resolve(button, value);
        match self {
            Self::Row(v) => Content::Row(v.iter().map(child).collect()),
            Self::Column(v) => Content::Column(v.iter().map(child).collect()),
            Self::Value(field) => Content::Value(value(*field)),
            Self::Button(id) => Content::Button(button(id)),
        }
    }
}

pub(super) fn project(
    snapshot: &Snapshot,
    p: &Package,
    w: &Window,
    state: &AppState,
    l: &Localizer,
) -> Content {
    let button = |id: &str| Control {
        id: id.to_owned(),
        row: dock::button(snapshot, p, id, state, l.locale(), None),
    };
    let Some(layout) = &w.layout else {
        return Content::Column(w.buttons.iter().map(|id| Content::Button(button(id))).collect());
    };
    let target = EditTarget::capture(state);
    layout.resolve(&button, &|field| {
        display_value(
            l,
            field,
            target.as_ref().and_then(|t| t.sample(state, field)),
        )
    })
}

pub(super) fn display_value(l: &Localizer, field: Field, setting: Option<Setting>) -> String {
    let label = field_label(l, field);
    let value = match setting {
        Some(Setting::Position([x, y]) | Setting::Anchor([x, y])) => {
            format!("{x:.1}, {y:.1} px")
        }
        Some(Setting::Scale([x, y])) => format!("{:.1}%, {:.1}%", x * 100., y * 100.),
        Some(Setting::RotationDegrees(v)) => format!("{v:.1}°"),
        Some(Setting::Opacity(v)) => format!("{:.1}%", v * 100.),
        None => "—".to_owned(),
    };
    format!("{label}  {value}")
}

impl Content {
    pub(super) fn enabled_action(&self, command: &str) -> Option<&super::Action> {
        match self {
            Self::Button(Control { id, row: (_, action, true) }) if id == command => Some(action),
            Self::Row(nodes) | Self::Column(nodes) => {
                nodes.iter().find_map(|n| n.enabled_action(command))
            }
            _ => None,
        }
    }

    pub(super) fn widget(&self, surface: super::Uuid) -> Box<dyn Widget> {
        match self {
            Self::Button(Control { id, row: (title, _, enabled) }) => Box::new(
                Button::new(title.clone()).on_click(dock::invoke(surface, id)).enabled(*enabled),
            ),
            Self::Value(text) => Box::new(Label::new(text.clone())),
            Self::Row(nodes) => Box::new(
                FlexContainer::row(
                    nodes.iter().map(|n| FlexChild::flex(n.widget(surface), 1.)).collect(),
                )
                .with_gap(6.),
            ),
            Self::Column(nodes) => Box::new(
                FlexContainer::column(
                    nodes.iter().map(|n| FlexChild::fixed(n.widget(surface))).collect(),
                )
                .with_gap(6.),
            ),
        }
    }
}

pub(super) fn field_label(l: &Localizer, field: Field) -> String {
    l.text(match field {
        Field::Position => "extension-position",
        Field::Scale => "extension-scale",
        Field::RotationDegrees => "extension-rotation",
        Field::Anchor => "extension-anchor",
        Field::Opacity => "extension-opacity",
    })
}
