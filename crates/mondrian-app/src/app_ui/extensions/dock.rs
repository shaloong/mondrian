//! Extension tabs use the normal persisted dock tree. The layout only stores
//! identity. Titles, actions and availability come from the current snapshot.
use super::{
    available,
    manifest::{Package, Window},
    Action, AppState, AppUiLocale, Localizer, Snapshot, Uuid,
};
use anyhow::{ensure, Context, Result};
use mondrian_editor_state::state::PanelKind;
use mondrian_ui_core::Widget;
use mondrian_ui_widgets::{Button, FlexChild, FlexContainer, Label, ScrollView};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub(super) fn panel_id(package: &str, window: &str) -> Uuid {
    let digest = blake3::hash(format!("mondrian.workbench.panel.v1/{package}#{window}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    Uuid::from_bytes(bytes)
}

pub(super) type Row = (String, Action, bool);

pub(super) fn buttons(
    snapshot: &Snapshot,
    p: &Package,
    w: &Window,
    state: &AppState,
    locale: AppUiLocale,
    ticket: Option<Uuid>,
) -> Vec<Row> {
    w.buttons
        .iter()
        .map(|id| button(snapshot, p, id, state, locale, ticket))
        .collect()
}

pub(super) fn button(
    snapshot: &Snapshot,
    p: &Package,
    id: &str,
    state: &AppState,
    locale: AppUiLocale,
    ticket: Option<Uuid>,
) -> Row {
    let command = p.commands.iter().find(|c| c.id == id).expect("validated command");
    let full = format!("{}#{id}", p.id);
    let enabled = available(snapshot, &full, state);
    (
        snapshot.label(locale, &full, &command.title),
        snapshot.action(state, full, ticket),
        enabled,
    )
}

#[derive(Debug)]
struct View {
    title: String,
    owner: String,
    content: super::layout::Content,
    web: Option<super::web::Projection>,
}

#[derive(Clone, Debug, Default)]
pub(in crate::app_ui) struct DockViews {
    entries: Arc<HashMap<Uuid, View>>,
    missing: String,
    // Local to the live model, never shared with its tab factories. A successful
    // extension dispatch requests a fresh model before the next UI turn.
    submitted: HashSet<Uuid>,
}
impl DockViews {
    pub(in crate::app_ui) fn project(state: &AppState, localizer: &Localizer) -> Self {
        let locale = localizer.locale();
        let mut entries = HashMap::new();
        if let Some(snapshot) = super::current() {
            for owner in snapshot.inventory.packages.iter().filter(|i| i.enabled) {
                let p = &owner.package;
                for w in p.windows.iter().filter(|w| w.dock) {
                    let key = format!("{}#{}", p.id, w.id);
                    let content = super::layout::project(&snapshot, p, w, state, localizer);
                    let web = w.web.as_ref().map(|source| {
                        source.project(state, localizer, &content, owner, snapshot.token)
                    });
                    entries.insert(
                        panel_id(&p.id, &w.id),
                        View {
                            title: snapshot.label(locale, &key, &w.title),
                            owner: p.id.clone(),
                            content,
                            web,
                        },
                    );
                }
            }
        }
        Self {
            entries: Arc::new(entries),
            missing: localizer.text("extension-missing"),
            submitted: HashSet::new(),
        }
    }

    pub(in crate::app_ui) fn title(&self, id: Uuid) -> &str {
        self.entries.get(&id).map_or(&self.missing, |v| &v.title)
    }

    pub(in crate::app_ui) fn has_web(&self) -> bool {
        self.entries.values().any(|v| v.web.is_some())
    }

    pub(in crate::app_ui) fn widget(&self, id: Uuid, locale: AppUiLocale) -> Box<dyn Widget> {
        let Ok(l) = Localizer::new(locale) else {
            return Box::new(Label::new(self.missing.clone()));
        };
        if let Some(web) = self.entries.get(&id).and_then(|v| v.web.as_ref()) {
            return Box::new(super::web::Surface::new(id, web.clone(), &l));
        }
        let mut scroll = ScrollView::new(None);
        let mut rows = Vec::new();
        if let Some(view) = self.entries.get(&id) {
            rows.push(FlexChild::fixed(Box::new(
                Label::new(view.owner.clone()).muted(),
            )));
            rows.push(FlexChild::fixed(view.content.widget(scroll.id().0)));
        } else {
            rows.push(FlexChild::fixed(Box::new(Label::new(self.missing.clone()))));
        }
        rows.push(FlexChild::fixed(Box::new(
            Button::new(l.text("extension-close-panel"))
                .on_click(Action::TogglePanel(PanelKind::Extension(id))),
        )));
        scroll.replace_child(Box::new(FlexContainer::column(rows).with_gap(6.0)));
        Box::new(scroll)
    }
}

// Only the message is supplied by panel content. The mount is stamped by
// its host. It is distinct from the stable, persisted panel identity.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PanelMessage {
    api: u32,
    command: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    surface: Uuid,
    message: PanelMessage,
}

pub(super) fn invoke(surface: Uuid, command: &str) -> Action {
    Action::Custom {
        namespace: super::NAMESPACE.into(),
        name: "panel".into(),
        payload: serde_json::json!(Envelope {
            surface,
            message: PanelMessage { api: 1, command: command.to_owned() }
        }),
    }
}

// Each tab switch or reconstruction installs a fresh root under PanelSlot.
// Stop at slots so a sender can never be mistaken for another panel's child.
fn mounted_panel(
    widget: &dyn Widget,
    surface: Uuid,
    command: &str,
) -> Option<(Uuid, Option<super::PanelInput>)> {
    if let Some(kind) = widget.panel_kind() {
        let PanelKind::Extension(id) = kind else {
            return None;
        };
        let root = widget.child(0)?;
        if let Some(web) = root.as_any().and_then(|a| a.downcast_ref::<super::web::Surface>()) {
            return web.input_for(surface, command).map(|input| (id, input));
        }
        return (root.id().0 == surface).then_some((id, None));
    }
    (0..widget.child_count())
        .find_map(|index| mounted_panel(widget.child(index)?, surface, command))
}

impl DockViews {
    pub(in crate::app_ui) fn resolve<'a>(
        &mut self,
        roots: impl IntoIterator<Item = &'a dyn Widget>,
        action: &Action,
        state: &AppState,
        locale: AppUiLocale,
        dialog: Option<Uuid>,
    ) -> Result<Option<super::Request>> {
        let Action::Custom { namespace, name, payload } = action else {
            return Ok(None);
        };
        if namespace != super::NAMESPACE || name != "panel" {
            return super::resolve(action, state, locale, dialog);
        }
        ensure!(dialog.is_none(), "panel is not interactive");
        let Envelope { surface, message } = serde_json::from_value(payload.clone())?;
        ensure!(message.api == 1, "unsupported panel message");
        let (id, input) = roots
            .into_iter()
            .find_map(|root| mounted_panel(root, surface, &message.command))
            .context("panel no longer mounted")?;
        ensure!(!self.submitted.contains(&id), "panel already submitted");
        let action = self
            .entries
            .get(&id)
            .and_then(|view| view.content.enabled_action(&message.command))
            .context("unavailable panel command")?;
        let request = super::resolve_with_input(action, state, locale, None, input)?;
        if request.is_some() {
            self.submitted.insert(id);
        }
        Ok(request)
    }
}
