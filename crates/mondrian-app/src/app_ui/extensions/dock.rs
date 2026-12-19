//! Extension tabs use the normal persisted dock tree. The layout only stores
//! identity. Titles, actions and availability come from the current snapshot.
use super::{
    available,
    manifest::{Package, Window},
    Action, AppState, AppUiLocale, Localizer, Snapshot, Uuid,
};
use mondrian_editor_state::state::PanelKind;
use mondrian_ui_core::Widget;
use mondrian_ui_widgets::{Button, FlexChild, FlexContainer, Label, ScrollView};
use std::{collections::HashMap, sync::Arc};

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
}

#[derive(Clone, Debug, Default)]
pub(in crate::app_ui) struct DockViews {
    entries: Arc<HashMap<Uuid, View>>,
    missing: String,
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
                    entries.insert(
                        panel_id(&p.id, &w.id),
                        View {
                            title: snapshot.label(locale, &key, &w.title),
                            owner: p.id.clone(),
                            content: super::layout::project(&snapshot, p, w, state, localizer),
                        },
                    );
                }
            }
        }
        Self {
            entries: Arc::new(entries),
            missing: localizer.text("extension-missing"),
        }
    }

    pub(in crate::app_ui) fn title(&self, id: Uuid) -> &str {
        self.entries.get(&id).map_or(&self.missing, |v| &v.title)
    }

    pub(in crate::app_ui) fn widget(&self, id: Uuid, locale: AppUiLocale) -> Box<dyn Widget> {
        let Ok(l) = Localizer::new(locale) else {
            return Box::new(Label::new(self.missing.clone()));
        };
        let mut rows = Vec::new();
        if let Some(view) = self.entries.get(&id) {
            rows.push(FlexChild::fixed(Box::new(
                Label::new(view.owner.clone()).muted(),
            )));
            rows.push(FlexChild::fixed(view.content.widget()));
        } else {
            rows.push(FlexChild::fixed(Box::new(Label::new(self.missing.clone()))));
        }
        rows.push(FlexChild::fixed(Box::new(
            Button::new(l.text("extension-close-panel"))
                .on_click(Action::TogglePanel(PanelKind::Extension(id))),
        )));
        Box::new(ScrollView::new(Some(Box::new(
            FlexContainer::column(rows).with_gap(6.0),
        ))))
    }
}
