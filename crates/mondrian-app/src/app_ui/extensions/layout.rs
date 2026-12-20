//! The projection keeps host actions. Widgets receive labels and local command
//! names, never invocation payloads, parameter addresses or project state.
use super::{
    dock::{self, Row},
    manifest::{Package, Window},
    query::{self, Readout},
    AppState, Localizer, Snapshot,
};
use anyhow::{ensure, Result};
use mondrian_ui_core::Widget;
use mondrian_ui_widgets::{Button, FlexChild, FlexContainer, Label};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Layout<B = String, V = Readout> {
    Row(Vec<Self>),
    Column(Vec<Self>),
    Button(B),
    Value(V),
}

#[derive(Clone, Debug, PartialEq)]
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
                package.commands.iter().any(|c| c.id == *id && c.panel_field().is_none()),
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
        value: &impl Fn(Readout) -> String,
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
    let rows = (snapshot.active_package(&p.id).is_some_and(|i| i.may_read_selection(state))
        && layout.reads_selection())
    .then(|| query::rows(state, 1))
    .flatten();
    let row = rows.as_ref().and_then(|r| r.first());
    layout.resolve(&button, &|field| field.display(l, row))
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
